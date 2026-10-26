use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
use crate::domain::named_presets::NamedPreset;
use crate::domain::virtual_path::{location_match_key, same_location};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// 設定スキーマの現行バージョン番号。
///
/// スキーマを破壊的に変更する（キー名変更・型変更・フィールド廃止など）たびに
/// この値をインクリメントし、対応する migration を
/// `infrastructure::config_migration::MIGRATIONS` に追加する。
///
/// version フィールドが存在しない設定ファイルは v0 とみなされる
/// （version 番号導入前のスキーマ）。
///
/// 逆に**読みを緩めるだけの変更は migration 不要**。たとえば必須フィールドへの
/// `#[serde(default)]` 付与（#1289）は、キー名も型も変えず、既に書かれている値の読み方も
/// 変えない（欠けていたキーが失敗ではなく既定になるだけ）ため、バージョンは据え置く。
pub const CURRENT_CONFIG_VERSION: u32 = 2;

pub trait ConfigStore: Send + Sync {
    fn load(&self) -> AppConfig;
    fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>>;
}

/// 設定ファイルを読めず、設定**全体**が既定へ落ちたときの失敗種別（#1290）。
///
/// [`ConfigStore::load`] は起動を妨げないために失敗を握り潰して `AppConfig::default()` を
/// 返す。この静かさのままだと利用者には「書いたのに効かない」としか見えず、実装のバグと
/// 区別が付かない（#1289 の原因特定が実際に遠回りになった）。そのため起動時の 1 回だけは
/// `ConfigRepository::load_reporting` で失敗を受け取り、トーストで通知する。
///
/// `load` を通す残りの呼び出し（選択が動くたびに走るホットパスを含む）は従来どおり
/// 失敗を無視する。通知は起動時に 1 度だけ出すもので、読み直しのたびに出すものではない。
///
/// 失敗の詳細（`missing field ...` などの原文）はトーストの幅に載らないため、
/// 種別だけを持ち、詳細は従来どおり warn ログに残す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigLoadFailure {
    /// ファイルは存在するが読み取れなかった（権限・ロック・I/O エラー）。
    Read,
    /// TOML として解析できなかった（構文が壊れている）。
    Parse,
    /// TOML としては読めたが `AppConfig` へ変換できなかった（キーの型が合わないなど）。
    Deserialize,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RegisteredFolder {
    pub path: String,
    pub label: Option<String>,
    /// #1359: カスケード宛先メニュー（copy-to-folder-menu / move-to-folder-menu）で
    /// このフォルダー配下を階層サブメニューとして展開する。既定 false で、false のときは
    /// 保存時にキーごと省略する（既存の設定ファイルの見た目を変えない）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub cascade: bool,
    /// #1461: `/名前` で開くための別名。None のときは保存時にキーごと省略する。
    /// 綴りの規則と重複の扱いは `application::location_alias` / `RegisteredFolderManager::set_alias`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl RegisteredFolder {
    pub fn new(path: String) -> Self {
        Self {
            path,
            label: None,
            cascade: false,
            alias: None,
        }
    }

    /// UI表示に使う文字列を返す。label が None の場合はパスの末尾コンポーネントを使う。
    /// https:// URL のセグメントはパーセントデコードして返す。それ以外のパスは変換しない。
    pub fn display_label(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        let seg = self
            .path
            .rsplit(['\\', '/'])
            .find(|s| !s.is_empty())
            .unwrap_or(&self.path);
        // scheme:// 形式（https / file / archive）はセグメントがパーセントエンコード
        // されているためデコードする。ネイティブパス（C:\...）はデコードしない
        // （実在ディレクトリ名の % を変えないため）。
        if self.path.starts_with("https://")
            || self.path.starts_with("file://")
            || self.path.starts_with("archive://")
        {
            urlencoding::decode(seg)
                .map(|s| s.into_owned())
                .unwrap_or_else(|_| seg.to_string())
        } else {
            seg.to_string()
        }
    }
}

/// フォルダー単位・グローバル既定のビュー設定（Dolphin `ViewProperties` 相当・#478）。
///
/// 各フィールドは `Option` で、未指定は上位のフォールバック（フォルダー個別 → グローバル既定
/// → ハードコード既定）へ委ねる。これにより「ピクチャは大アイコン、ドキュメントは詳細」の
/// ようなフォルダーごとの設定と、全体の既定値を同一スキーマで階層表現する。
///
/// 本Issue(#478)で実際に読み書きするのはソート（`sort_role` / `sort_descending`）のみ。
/// 残りのフィールドは器として定義しておき、後続Issueが同じ保存経路へ配線する:
/// `view_mode` → #535, `column_widths` → #834, `show_hidden` → #835, `visible_columns` → #836。
///
/// `sort_role` は application 層の `SortRole` と文字列で相互変換する（domain 層は application に
/// 依存しないため、enum ではなく文字列で保持し、変換は `SortRole::as_config_str` /
/// `SortRole::from_config_str` が担う）。
/// `ViewProperties.group_role` に入れる「明示的にグループ化しない」の値（#880）。
///
/// このフィールドは 3 状態を持つ: キー無し（＝上位へフォールバック）/ この値（＝グループ化
/// しないと決めた）/ ロール名（＝その基準でグループ化）。キーを消す実装にすると、グローバル
/// 既定でグループ化しているときにフォルダー個別の解除が効かなくなる。
///
/// `SortRole::from_config_str` はこの値を未知として `None` を返すため、解決側は素通しで
/// 「グループ化なし」になる。
pub const GROUP_ROLE_NONE: &str = "none";

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ViewProperties {
    /// 表示モード（"details" / "grid" 等）。将来 #535 が使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_mode: Option<String>,
    /// ソート基準（"name" / "size" / "modified" / "created" / "type" / メタデータ列 #1385 の
    /// "date_taken" / "dimensions" / "title" / "artist" / "album" / "pages"）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_role: Option<String>,
    /// ソートが降順か。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_descending: Option<bool>,
    /// 副ソートキー（多段ソート、#1462）。要素は `"<role>:asc"` / `"<role>:desc"`
    /// （`<role>` は `sort_role` と同じ文字列空間）。主キーの次から優先順に並ぶ。
    /// `sort_role` と組で解決する（同じ階層から取る）ため、キー無し＝副キー無し。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_then: Option<Vec<String>>,
    /// 隠しファイルを表示するか。将来 #835 が使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_hidden: Option<bool>,
    /// 表示する列。将来 #836 が使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_columns: Option<Vec<String>>,
    /// 列名 → 幅(px)。将来 #834 が使用。BTreeMap でキー順を安定させ TOML 差分を抑える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_widths: Option<BTreeMap<String, i32>>,
    /// グリッド表示のアイコンサイズ段（"medium" / "large" / "extra-large"）。#883 が使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_size: Option<String>,
    /// グループ表示の基準（"name" / "size" / "modified" / "created" / "type"）。#880 が使用。
    /// メタデータの基準（#1385）はグループ化できず、解決時に「グループ化なし」へ倒す。
    ///
    /// `sort_role` と同じ文字列空間（`SortRole::as_config_str`）を使う。キーが無い＝グループ化
    /// しない、が既定。折りたたみ状態は保存しない（一覧を開き直せば全展開）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_role: Option<String>,
}

/// `pinned_folders` を文字列配列（現行）と `{path=...}` テーブル配列（旧形式）の
/// どちらからでも読み込む。旧形式は `path` を取り出して文字列配列へ吸収する（#657）。
fn deserialize_pinned_folders<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Str(String),
        Table { path: String },
    }
    let entries: Option<Vec<Entry>> = Option::deserialize(deserializer)?;
    Ok(entries.map(|list| {
        list.into_iter()
            .map(|e| match e {
                Entry::Str(s) => s,
                Entry::Table { path } => path,
            })
            .collect()
    }))
}

/// `registered_folders` を読み込み、**`path` を持たない（または空白だけの）エントリだけ**を
/// 捨てる（#1289）。他のエントリと設定ファイル全体はそのまま残る。
///
/// `path` は値が無いと意味を成さない（登録フォルダーの同定・トグル解除が `path` の等値比較）
/// ため、`#[serde(default)]` で空文字にすると「どこへも行かない空行」がブックマーク一覧に
/// 出てしまう。かといって必須フィールドのままだと 1 エントリの書き損じで
/// [`ConfigRepository::load`] が**設定ファイルを丸ごと捨てて**既定へ落ちる。
/// そこで「そのエントリだけ捨てる」を選ぶ（`FileColorConfig` の「解釈できない項目は
/// その 1 行だけを捨てる」と同じ方針）。
///
/// [`ConfigRepository::load`]: crate::infrastructure::config_repository::ConfigRepository
fn deserialize_registered_folders<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<RegisteredFolder>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct Entry {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        cascade: bool,
        #[serde(default)]
        alias: Option<String>,
    }
    let entries: Option<Vec<Entry>> = Option::deserialize(deserializer)?;
    Ok(entries.map(|list| {
        list.into_iter()
            .filter_map(|entry| {
                let path = entry.path?;
                if path.trim().is_empty() {
                    return None;
                }
                Some(RegisteredFolder {
                    path,
                    label: entry.label,
                    cascade: entry.cascade,
                    alias: entry.alias,
                })
            })
            .collect()
    }))
}

/// タブの色分け・カスタム名 1 件（#1437）。`path` は `VirtualPath::to_canonical_url()` の
/// 正規 URL 文字列で、同じ `path` を開いた全タブへ同じ `color` / `label` が適用される。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TabDecorationEntry {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// `tab_decorations` を読み込み、**`path` を持たない（または空白だけの）エントリ**、および
/// **`color` も `label` も持たないエントリ**（＝装飾として無意味）だけを捨てる（#1289 と
/// 同じ方針、[`deserialize_registered_folders`] を参照）。他のエントリと設定ファイル全体は
/// そのまま残る。色文字列自体の妥当性はここでは検査しない（未知の色は読み出し側
/// （`TabDecorationManager::load_state`）が `None` へ落とす）。
fn deserialize_tab_decorations<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<TabDecorationEntry>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct Entry {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
    }
    let entries: Option<Vec<Entry>> = Option::deserialize(deserializer)?;
    Ok(entries.map(|list| {
        list.into_iter()
            .filter_map(|entry| {
                let path = entry.path?;
                if path.trim().is_empty() {
                    return None;
                }
                if entry.color.is_none() && entry.label.is_none() {
                    return None;
                }
                Some(TabDecorationEntry {
                    path,
                    color: entry.color,
                    label: entry.label,
                })
            })
            .collect()
    }))
}

/// アプリケーション全体の設定（`config.toml` のトップレベル）。
///
/// # 欠損フィールドは全体を巻き込まない（#1289）
///
/// struct 全体に `#[serde(default)]` を付け、**書かれていないキーはそのフィールドだけが
/// [`AppConfig::default`] の値になる**ようにしている。これが無いと、必須フィールドを 1 つでも
/// 欠く設定ファイルはデシリアライズに失敗し、[`ConfigRepository::load`] が
/// **設定ファイルを丸ごと捨てて**既定へ戻してしまう（利用者からは「書いた設定が全部効かない」
/// という実装バグに見える）。`last_compress_format` / `new_tab_location` を enum ではなく
/// 文字列で持つのと同じ配慮を、フィールドの有無についても効かせる。
///
/// フィールド単位ではなく**コンテナ属性**なのは、後から非 `Option` のフィールドを足しても
/// 同じ壊れ方が再発しないようにするため（入口ごとの手当ては入口を足すたびに漏れる）。
/// ネストしたセクションにも同じ理由で個別に付けてある（[`WindowConfig`] /
/// [`HistoryConfig`] / [`ThemeConfig`]）。
///
/// なお全体フォールバックが残るのは「TOML として壊れている」「型が合わない」場合だけになる。
///
/// [`ConfigRepository::load`]: crate::infrastructure::config_repository::ConfigRepository
#[derive(Default, Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct AppConfig {
    /// 設定スキーマのバージョン番号。
    ///
    /// ファイルからの読み込み時、欠如している場合は 0（version 導入前のスキーマ）
    /// とみなされ、`CURRENT_CONFIG_VERSION` まで migration が順次適用される。
    /// 保存時は常に `CURRENT_CONFIG_VERSION` が書き込まれる。
    #[serde(default)]
    pub version: u32,
    /// ウィンドウ位置・サイズ・ペイン構成。`[window]` セクションごと無い設定ファイルでも
    /// このフィールドだけが既定になる（struct 全体の `#[serde(default)]` が効く）。
    pub window: WindowConfig,
    pub language: Option<String>,
    pub theme: Option<ThemeConfig>,
    pub history: Option<HistoryConfig>,
    pub sharepoint: Option<SharePointConfig>,
    pub onedrive: Option<OneDriveConfig>,
    pub google_drive: Option<GoogleDriveConfig>,
    pub dropbox: Option<DropboxConfig>,
    /// Box の OAuth クライアント情報。`box` は Rust の予約語のためフィールド名は
    /// `box_storage` とし、toml セクション名は `[box]` になるよう serde で rename する。
    #[serde(rename = "box")]
    pub box_storage: Option<BoxConfig>,
    /// pCloud の設定（#2534）。資格情報は持たない（埋め込みの公開 client_id とトークンフロー）。
    pub pcloud: Option<PCloudConfig>,
    /// 登録フォルダー（ブックマーク）の一覧。
    ///
    /// `path` を欠くエントリは読み込み時に**そのエントリだけ**捨てる
    /// （[`deserialize_registered_folders`] を参照）。
    #[serde(default, deserialize_with = "deserialize_registered_folders")]
    pub registered_folders: Option<Vec<RegisteredFolder>>,
    /// 左ペイン「ピン留め」セクション（#657）のピン一覧。`registered_folders`（登録フォルダー
    /// 機能）とは独立した別管理で、Explorer のクイックアクセスとも非連動。`VirtualPath` の
    /// 正規 URL 文字列でパスを保持するため、クラウドパス（`gdrive://` 等）もピン留めできる。
    ///
    /// `None`（キー未存在）は「一度も初期化されていない」状態で、初回起動時に既定セット
    /// （デスクトップ/ダウンロード/ドキュメント）を seed する。`Some([])`（空リスト）は
    /// ユーザーが全ピンを解除した状態で、再 seed しない（両者を区別するため保存時は空でも
    /// `Some([])` を書き出す）。
    ///
    /// ピンはラベルを持たない（表示名はパスから解決）ため、`registered_folders` の
    /// `[[registered_folders]]` テーブル配列とは異なり、`pinned_folders = ["...", "..."]` の
    /// 文字列配列 1 個で保存する。
    ///
    /// 読み込みは旧形式（`[[pinned_folders]]` の `{path=...}` テーブル配列）も許容し、
    /// `path` を取り出して文字列配列へ吸収する（開発途上で形式を変えたため後方互換）。
    #[serde(default, deserialize_with = "deserialize_pinned_folders")]
    pub pinned_folders: Option<Vec<String>>,
    /// フォルダー単位のビュー設定（#478）。`VirtualPath` の正規 URL（`to_canonical_url()`）を
    /// キーに、そのフォルダーで最後に使われたソート等を保持する。未登録フォルダーは
    /// [`view_defaults`](Self::view_defaults) → ハードコード既定へフォールバックする。
    /// `None`（キー未存在）はまだ 1 件も保存されていない状態。
    ///
    /// TOML ではパス文字列をクオートキーにしたテーブルになる
    /// （`[folder_views."file:///C:/..."]` の下に `sort_role` 等）。`#[serde(flatten)]` は
    /// `toml::Value::try_into`（`ConfigRepository::load` の経路）でフィールドを取りこぼすため
    /// 使わず、`BTreeMap<String, ViewProperties>` で「キー → ネストしたテーブル」として持つ
    /// （BTreeMap によりキー順が安定し TOML 差分も抑えられる）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_views: Option<BTreeMap<String, ViewProperties>>,
    /// ビュー設定のグローバル既定（#478）。フォルダー個別（[`folder_views`](Self::folder_views)）が
    /// 未指定の項目を解決する一段目のフォールバック。ここも未指定ならハードコード既定
    /// （ソートは Name 昇順）を使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_defaults: Option<ViewProperties>,
    /// キーバインディングのカスタマイズ（#41）。`"chord" = "コマンド名"` のマップで、
    /// 既定のキー割当を上書きする（既定表と適用ロジックは presentation 層の
    /// `keyboard::binding` にある）。
    ///
    /// キー（TOML のキー）は `"K"` / `"Shift+C"` / `"Ctrl+Insert"` / `"Delete"` のような
    /// chord 文字列、値はコマンド名（例 `"new_folder"` / `"delete"` / `"tree_info"`）。
    /// 値が空文字列のエントリはその chord を無効化する。
    ///
    /// 記載のない chord は既定のまま。**平らな値**を書くとその chord は全フォーカス文脈で
    /// 再定義される（scope はコマンド名から導出）。文脈別に書きたいときは `[keybindings.list]`
    /// / `[keybindings.tree]` のサブテーブル（[`KeybindingEntry::Section`]）を使う。節の chord は
    /// **その文脈だけ**を置き換え、平らな値の後に重ねる（同じ chord を両方が触れば節が勝つ）。
    /// 不正なコマンド名・パース不能な chord・
    /// 予約キー（`Ctrl` を伴わない `/` `:` `S`（`Shift` / `Alt` 併用も含む）・インクリメンタル
    /// サーチの起動修飾＋英字（既定は `Ctrl`+英字 / `Ctrl+Shift`+英字）・`Ctrl+Alt`+英字・
    /// 修飾に依らない `Enter`/`Esc`/`Tab`/`Backspace`・`Ctrl` を伴わない `Shift+Q`（`Alt` 併用も
    /// 含む）・`Alt+F4`/`Alt+Space`）への割当は起動時に
    /// `log::warn!` してスキップし、既定へフォールバックする。正典は
    /// [`parse::is_reserved`](crate::presentation::keyboard::binding::parse::is_reserved)
    /// （`F5` は #1044 で、`F11` は #1531 で、`PageUp`/`PageDown` 単独は #1575 で予約から外れた）。
    ///
    /// 素通し集合のキー（矢印・`PageUp`/`PageDown`・`F10`）は予約ではないが、**書いた chord
    /// そのものを押したときだけ**効く（修飾フォールバックもフォーカス跨ぎもしない。#1575）。
    ///
    /// `folder_views` と同じく `#[serde(flatten)]` は使わず（`toml::Value::try_into` で
    /// 取りこぼすため）、`BTreeMap<String, KeybindingEntry>` で「chord → コマンド名、または
    /// 節名 → (chord → コマンド名)」として持つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keybindings: Option<BTreeMap<String, KeybindingEntry>>,
    /// 既定キーバインドを選ぶキーボード配列（#1529）。[`KeyboardLayout::as_config_value`] の
    /// 文字列（`"jis"` / `"us"`）で保存する。
    ///
    /// `None` の場合、初回起動時に実際のキーボード配列を判定してこのフィールドに保存する
    /// （[`zip_filename_encoding`](Self::zip_filename_encoding) と同じ形）。以後は保存値に従い、
    /// キーボードを差し替えても勝手に書き換えない。`[keybindings]` の明示指定はこの上に重なる。
    /// 未知の値は JIS 扱い（[`KeyboardLayout::from_config_value`]）。enum ではなく文字列で持つ
    /// のは、綴り違い 1 つで `AppConfig` 全体のデシリアライズを落とさないため（#1446）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard_layout: Option<String>,
    /// ZIP のエントリ名復号に使う Windows コードページ番号。
    ///
    /// ZIP 仕様は UTF-8 フラグ未設定時のファイル名エンコーディングを規定しておらず、
    /// 作成側 OS のロケールに依存する (日本語 Windows なら CP932、英語 Windows なら CP1252 など)。
    /// 閲覧者の実行環境 (`CP_ACP`) を毎回参照するとロケールに暗黙依存してしまうため、
    /// 明示的に設定として保持する。
    ///
    /// `None` の場合、初回起動時にシステムの ANSI コードページを取得してこのフィールドに
    /// 保存する。例: 932 (CP932/Shift-JIS), 437 (CP437), 1252 (Windows-1252), 65001 (UTF-8)。
    pub zip_filename_encoding: Option<u32>,
    /// 圧縮コマンドで前回選んだアーカイブ形式（#866）。[`ArchiveFormat::config_key`] の文字列
    /// （`"zip"` / `"7z"` / `"tar.gz"` …）で保存する。`None` および未知の値は既定（ZIP）扱い。
    ///
    /// enum を直に載せないのは、未知の値 1 つで `AppConfig` 全体のデシリアライズが失敗し、
    /// `ConfigRepository::load` が**設定をまるごと既定へ戻して**しまうため（`new_tab_location`
    /// と同じ理由）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compress_format: Option<String>,
    /// 圧縮コマンドで前回選んだ圧縮レベル（#1454）。[`CompressionLevel::config_key`] の文字列
    /// （`"store"` / `"normal"` / `"best"` …）で保存する。`None` および未知の値は既定（標準）扱い。
    ///
    /// 文字列で持つ理由は `last_compress_format` と同じ。**形式と対にして覚えるのではなく
    /// 1 つだけ**持つ——「速く済ませたい」「小さくしたい」は形式ではなくその時の目的で決まる
    /// ので、形式ごとに別の値を覚えると次に開いたときの選択が予想できなくなる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compress_level: Option<String>,
    /// 展開コマンドで前回チェックが入っていたか——「書庫の中身が単一のフォルダーだけなら
    /// その階層を作らない」（#1364）。`None` は既定（＝作る＝従来の挙動）。
    ///
    /// 覚えるのは**利用者がダイアログで選んだ値**で、`last_compress_format` と同じ扱い。
    /// 剥がせる書庫かどうかの判定は書庫を開いた側が持つので、ここに入るのは意思だけである。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_extract_skip_single_root: Option<bool>,
    /// 新規フォルダー作成で前回チェックが入っていたか——「作成後にこのフォルダーを開く」
    /// （#1483）。`None` は既定（＝開かない＝従来の挙動）。
    ///
    /// 覚えるのは**利用者がダイアログで選んだ値**で、`last_extract_skip_single_root` と同じ扱い。
    /// 1 回きりのチェックでは「作ってすぐその中で作業を始める」流れが 1 手も短くならないので、
    /// この行は記憶する側に置く。設定ダイアログには出さない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_create_dir_enter_created: Option<bool>,
    /// 一括リネームの名前付きプリセット（#1452）。`[[batch_rename_presets]]` の配列で、
    /// **並び順がダイアログのドロップダウンの並び順**（＝保存した順）。
    ///
    /// セクションごと無い旧 config は「登録 0 件」として扱う（ドロップダウンが空になるだけ）。
    /// 設定ダイアログには出さず、一括リネームダイアログで保存・削除したときだけ更新される。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_rename_presets: Option<Vec<BatchRenamePresetConfig>>,
    /// パターンマークの名前付きプリセット（#1487）。`[[mark_pattern_presets]]` の配列で、
    /// **並び順が「プリセットでマーク」のポップアップの並び順**。
    ///
    /// セクションごと無い旧 config は「登録 0 件」として扱う（ドロップダウンが空になるだけ）。
    /// 設定ダイアログの「パターンマーク」で保存・削除したときだけ更新される。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_pattern_presets: Option<Vec<MarkPatternPresetConfig>>,
    /// 保存可能フィルターの名前付きプリセット（#1451）。`[[saved_filters]]` の配列で、
    /// **並び順が設定パネルの一覧の並び順**（＝保存順）。
    ///
    /// セクションごと無い旧 config は「登録 0 件」として扱う。設定ダイアログの「保存した
    /// フィルター」で保存・削除したときだけ更新される。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_filters: Option<Vec<SavedFilterConfig>>,
    /// 起動時の更新チェック（#803）。セクションごと無い旧 config は既定（有効・未チェック）
    /// として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_check: Option<UpdateCheckConfig>,
    /// 常駐運用（#1441）。セクションごと無い旧 config は既定（トレイ格納なし・ホットキーなし）
    /// として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident: Option<ResidentConfig>,
    /// タスクバーのジャンプリスト（#799）。セクションごと無い旧 config は既定
    /// （「最近」を載せる）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_list: Option<JumpListConfig>,
    /// 閲覧専用アプリ（ビューアー）の登録（#855）。セクションごと無い旧 config は「未登録」
    /// として扱う（`V` はトーストで知らせて何もしない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ViewerConfig>,
    /// `E`（編集）のエディター明示指定と複数選択時の扱い（#1490）。セクションごと無い旧
    /// config は「明示指定なし・カーソル行 1 件」として扱う（＝#1886 までの挙動）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorConfig>,
    /// 「差分ツールで比較」に使う外部差分ツールの指定（#1382）。セクションごと無い旧 config は
    /// 「明示指定なし」として扱う（WinMerge が見つかればそれを使う）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<DiffConfig>,
    /// `X` / Enter で開くアプリの拡張子別振り分け（#1358）。`[[open_rules]]` の配列で、
    /// **並びが評価順**（先頭から最初に一致した行で起動する）。
    ///
    /// キーごと無い旧 config は「振り分けなし」＝どの項目も Windows の関連付けで開く、という
    /// #1358 以前の挙動になる。一致する行が無いときも同じ経路へ落ちるので、**この表は
    /// 関連付けを置き換えるのではなく、上から被せるだけ**である。
    ///
    /// トップレベルの配列にしてあるのは、[`ViewerConfig`] と違ってフォールバックの
    /// 「単一の開くアプリ」を持たないため。落ちる先は設定ではなく OS なので、括る器が要らない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_rules: Option<Vec<LaunchRuleConfig>>,
    /// ユーザー定義外部コマンド（ランチャー）の登録（#867）。`[[user_commands]]` の配列で、
    /// **並び順がランチャーの並び順**（利用者が設定ダイアログで入れ替える）。
    ///
    /// セクションごと無い旧 config は「登録 0 件」として扱う（`Shift+X` はトーストで
    /// 知らせて何もしない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_commands: Option<Vec<UserCommandConfig>>,
    /// ユーザー定義外部コマンド全体に掛かる設定（#1345）。セクションごと無い旧 config は
    /// 既定として扱う。
    ///
    /// **登録の配列（`user_commands`）とは別のセクションにする。** `[[user_commands]]` は
    /// 配列なので、登録によらず全体に掛かる値を置く場所が無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_command: Option<UserCommandOptionsConfig>,
    /// 拡張子別の色分け表示（#865）。セクションごと無い旧 config は既定（内蔵パレットで
    /// 色分け・隠しファイルは淡色）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_colors: Option<FileColorConfig>,
    /// アイテム状態オーバーレイ（#479）。セクションごと無い旧 config は既定（有効）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlays: Option<OverlayConfig>,
    /// ファイルタグ（#641 / #1317）。セクションごと無い旧 config は既定（有効）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<TagConfig>,
    /// migemo 対応インクリメンタルサーチ（#864）。セクションごと無い旧 config は
    /// 「辞書未設定」として扱う（従来どおりの ASCII 前方一致）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migemo: Option<MigemoConfig>,
    /// インクリメンタルサーチの起動修飾キー（#1380）。セクションごと無い旧 config は
    /// 既定（正方向 `Ctrl` / 逆方向 `Ctrl+Shift`）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incremental_search: Option<IncrementalSearchConfig>,
    /// `search://` の実行（#651）。セクションごと無い旧 config は既定（Everything を使う）
    /// として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchConfig>,
    /// ペインの見せ方（#1429）。セクションごと無い旧 config は既定（減光しない）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panes: Option<PaneConfig>,
    /// 並べ替えの共通設定（#1357）。セクションごと無い旧 config は既定（自然順オン）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<SortConfig>,
    /// 詳細表示の列の共通設定（#1829）。セクションごと無い旧 config は既定
    /// （常時オートフィットしない＝従来どおり保存済みの列幅を使う）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<ColumnsConfig>,
    /// 即時フィルターの共通設定（#1442）。セクションごと無い旧 config は既定
    /// （「上へ」でフィルターを解除しない＝従来どおり即座に親へ移動）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<FilterConfig>,
    /// マウス・カーソルによる移動の既定動作（#1506）。セクションごと無い旧 config は既定
    /// （余白のダブルクリックでは移動しない＝従来どおり）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation: Option<NavigationConfig>,
    /// マウスジェスチャ（#1436）。セクションごと無い旧 config は既定（有効・L/R/U の既定割当・
    /// 行の上は右ドラッグ優先）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouse_gestures: Option<MouseGestureConfig>,
    /// コマンドバーの構成（#2604）。セクションごと無い旧 config は既定（#677/#1038 の現行構成）
    /// として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_bar: Option<CommandBarConfig>,
    /// プレビューのファイル送り（#1408）。セクションごと無い旧 config は既定
    /// （フォルダーの端で止まる＝**現行挙動**）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreviewConfig>,
    /// コピー / 移動でのアクセス権（ACL）の扱い（#1583）。セクションごと無い旧 config は既定
    /// （Windows の既定のまま＝**現行挙動**）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_operations: Option<FileOperationsConfig>,
    /// 操作確認ポリシー（#1484）。セクションごと無い旧 config は既定
    /// （削除だけ確認し、マークが無ければカーソル行を対象にする＝**現行挙動**）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmations: Option<ConfirmationsConfig>,
    /// ディレクトリ監視（自動更新）のチューニング（#1375）。セクションごと無い旧 config は
    /// 既定（デバウンス 150ms・項目数の閾値なし・除外なし）＝**現行挙動**として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchConfig>,

    /// アイコン取得の応答性チューニング（#1374）。セクションごと無い旧 config は
    /// 既定（通常モード・拡張子指定なし・タイムアウト無効）＝**現行挙動**として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icons: Option<IconConfig>,
    /// ネットワーク共有の到達性プローブ（#1376）。セクションごと無い旧 config は既定
    /// （2500ms の予算で TCP 445 を確かめてから列挙する）として扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkConfig>,
    /// タブの色分け・カスタム名（#1437）。`path` は `folder_views` と同じ `VirtualPath` の
    /// 正規 URL（`to_canonical_url()`）で持ち、同じパスを開いた全タブへ同じ色・名前が付く。
    ///
    /// `path` を欠く、または `color` も `label` も欠くエントリは読み込み時に**そのエントリ
    /// だけ**捨てる（[`deserialize_tab_decorations`] を参照）。
    #[serde(
        default,
        deserialize_with = "deserialize_tab_decorations",
        skip_serializing_if = "Option::is_none"
    )]
    pub tab_decorations: Option<Vec<TabDecorationEntry>>,
}

impl AppConfig {
    /// SharePoint を左ペインのツリールートに表示するか。未設定は無効扱い（既定オフ）。
    pub fn sharepoint_enabled(&self) -> bool {
        self.sharepoint
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// OneDrive を左ペインのツリールートに表示するか。未設定は無効扱い（既定オフ）。
    pub fn onedrive_enabled(&self) -> bool {
        self.onedrive
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Google Drive を左ペインのツリールートに表示するか。未設定は無効扱い（既定オフ）。
    pub fn google_drive_enabled(&self) -> bool {
        self.google_drive
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Google ネイティブ形式を持ち出すときの書き出し形式（#1885）。
    ///
    /// **未設定・未知の綴りは既定**（Drive 自身のダウンロード既定＝#1874 の固定値）へ倒れる。
    /// 倒し方は各形式の `from_config_key` が単独で持ち、ここには書かない——**読む場所は
    /// この 1 か所**で、解決した値は `ExportFormatCell` 経由で FS へ配る。
    pub fn google_export_formats(&self) -> crate::domain::google_export::GoogleExportFormats {
        use crate::domain::google_export::{
            DocumentFormat, DrawingFormat, GoogleExportFormats, PresentationFormat,
            SpreadsheetFormat,
        };
        let gd = self.google_drive.as_ref();
        let key = |pick: fn(&GoogleDriveConfig) -> Option<&String>| {
            gd.and_then(pick).map(String::as_str).unwrap_or_default()
        };
        GoogleExportFormats {
            document: DocumentFormat::from_config_key(key(|c| c.export_document.as_ref())),
            spreadsheet: SpreadsheetFormat::from_config_key(key(|c| c.export_spreadsheet.as_ref())),
            presentation: PresentationFormat::from_config_key(key(|c| {
                c.export_presentation.as_ref()
            })),
            drawing: DrawingFormat::from_config_key(key(|c| c.export_drawing.as_ref())),
        }
    }

    /// Dropbox を左ペインのツリールートに表示するか。未設定は無効扱い（既定オフ）。
    pub fn dropbox_enabled(&self) -> bool {
        self.dropbox
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Box を左ペインのツリールートに表示するか。未設定は無効扱い（既定オフ）。
    pub fn box_enabled(&self) -> bool {
        self.box_storage
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// pCloud を左ペインのツリールートに表示するか。未設定は無効扱い（既定オフ）。
    pub fn pcloud_enabled(&self) -> bool {
        self.pcloud
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(false)
    }

    /// 起動時に更新チェックを行うか（#803）。**未設定は有効**（クラウド連携と違い、
    /// 追加の資格情報も UI 変化も伴わないオプトアウト設定）。
    pub fn update_check_enabled(&self) -> bool {
        self.update_check
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// × と最小化でウィンドウを閉じずタスクトレイへ格納するか（#1441）。**未設定は無効**
    /// （オプトイン。閉じたつもりのプロセスが残る挙動の変化を伴うため既定で入れない）。
    pub fn tray_enabled(&self) -> bool {
        self.resident.as_ref().and_then(|c| c.tray).unwrap_or(false)
    }

    /// 前面化するグローバルホットキーの chord 文字列（#1441）。未設定・空文字列は
    /// `None`（登録しない）。文字列の解釈と検証は上位層（キー束縛と同じパーサ）が行い、
    /// ここは書かれた文字列を持つだけ。
    pub fn global_hotkey(&self) -> Option<&str> {
        self.resident
            .as_ref()
            .and_then(|c| c.hotkey.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// ファイル名中の連番を数値として比較するか（自然順, #1357）。**未設定は有効**
    /// （Explorer 準拠）。off にすると `1.txt` / `10.txt` / `2.txt` という素の辞書順に戻り、
    /// 名前の照合キーを作らないぶん大量件数でのソートも #1357 以前のコストへ戻る。
    pub fn natural_sort_enabled(&self) -> bool {
        self.sort
            .as_ref()
            .and_then(|c| c.natural)
            .unwrap_or(DEFAULT_NATURAL_SORT)
    }

    /// `search://` でローカルフォルダーを検索するとき、Everything の索引を使うか（#651）。
    /// **未設定は有効**（Everything が無い環境では何も変わらない——索引が無ければ走査へ落ちる）。
    pub fn everything_search_enabled(&self) -> bool {
        self.search
            .as_ref()
            .is_none_or(|s| s.is_everything_enabled())
    }

    /// 表示中の全列を常に内容へ合わせ続けるか（常時オートフィット, #1829）。**未設定は無効**
    /// ＝従来どおり保存済みの列幅（#834）で開く（減光 #1429 と同じオプトイン設定）。
    ///
    /// on のあいだ、列幅は**内容が決める**。保存済みの幅は使われず、オートフィットの結果も
    /// ドラッグで変えた幅も `ViewProperties.column_widths` へは書かれない（off に戻せば
    /// 保存済みの幅がそのまま復活する）。詳細は `docs/dev/specs/ui/listview.md`。
    pub fn auto_fit_columns_enabled(&self) -> bool {
        self.columns
            .as_ref()
            .and_then(|c| c.auto_fit)
            .unwrap_or(DEFAULT_AUTO_FIT_COLUMNS)
    }

    /// 幅が足りないとき優先度の低い列から自動で隠すか（#1422）。**未設定は有効**。
    /// 手動の可視集合（`visible_columns`）は書き換えず、描画対象から外すだけ。
    pub fn auto_hide_columns_enabled(&self) -> bool {
        self.columns
            .as_ref()
            .and_then(|c| c.auto_hide)
            .unwrap_or(DEFAULT_AUTO_HIDE_COLUMNS)
    }

    /// 即時フィルター中の「上へ」を、まずフィルター解除に充てるか（#1442）。**未設定は無効**
    /// ＝従来どおり 1 回で親フォルダーへ移動する（減光 #1429 と同じオプトイン設定）。
    ///
    /// on にすると、フィルターが**実際に掛かっている**あいだの「上へ」は移動せずフィルターだけを
    /// 解除し、もう一度押して初めて親へ移動する。判定を「フィルターモードか」ではなく
    /// 「掛かっているか」で行うのは、照合語が空（`/` を押しただけ）のときに解除へ倒すと
    /// 画面が何も変わらないままキーだけが飲まれるため。
    pub fn filter_clear_on_go_up(&self) -> bool {
        self.filter
            .as_ref()
            .and_then(|c| c.clear_on_go_up)
            .unwrap_or(false)
    }

    /// 保持フィルター（#1347）の照合語を、フォルダーを選んだコピー/移動とフォルダーサイズの
    /// 配下計算にも効かせるか（#2229）。**未設定は無効**。
    pub fn held_filter_scopes_operations(&self) -> bool {
        self.filter
            .as_ref()
            .and_then(|c| c.held_scopes_operations)
            .unwrap_or(false)
    }

    /// 全フォルダー共通の常時非表示パターン（#1457）。1 要素 1 パターンで、`None`/未設定は
    /// 空スライス（＝無効）へ畳む。照合器への組み立ては
    /// [`GlobalHideState`](crate::presentation::windows::window_state::GlobalHideState) が担う。
    pub fn global_hide_patterns(&self) -> &[String] {
        self.filter
            .as_ref()
            .and_then(|c| c.hide_patterns.as_deref())
            .unwrap_or(&[])
    }

    /// 一覧の余白（行のない領域）のダブルクリックで親フォルダーへ移動するか（#1506）。
    /// **未設定は無効**＝従来どおり何も起きない（即時フィルターの #1442 と同じオプトイン設定）。
    ///
    /// on にすると、詳細表示・グリッド表示で行に当たらないダブルクリックが「上へ」と同じ
    /// [`NavigationController::navigate_go_up`] を通る。誤爆したときの行き先が親フォルダー
    /// （＝戻る手段が常にある場所）に限られるとはいえ、余白は選択解除のために押す場所でもある
    /// ので、現行の操作感を変えずに済むオプトインにしてある。
    ///
    /// [`NavigationController::navigate_go_up`]:
    ///     crate::presentation::windows::window_state::NavigationController::navigate_go_up
    pub fn blank_double_click_goes_up(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.blank_double_click_go_up)
            .unwrap_or(false)
    }

    /// 一覧の端で ↑↓ が反対の端へ回り込むか（#1482）。**未設定は無効**。
    pub fn wrap_cursor(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.wrap_cursor)
            .unwrap_or(false)
    }

    /// グループ非表示の一覧で、左ペインの ← / 右ペインの → が親フォルダーへ移動するか（#1482）。
    /// **未設定は無効**。
    pub fn side_arrow_goes_up(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.side_arrow_go_up)
            .unwrap_or(false)
    }

    /// 親が無い場所で Backspace が `drives://` へ移動するか（#1482）。**未設定は無効**。
    pub fn root_backspace_opens_drives(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.root_backspace_drives)
            .unwrap_or(false)
    }

    /// ドライブごとの最終訪問ディレクトリ（#1350）を記憶するか。**未設定は有効**。
    pub fn remember_drive_dirs(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.remember_drive_dirs)
            .unwrap_or(true)
    }

    /// フォルダーごとの最後のカーソル位置（#1405）を記憶するか。**未設定は有効**。
    pub fn remember_cursor_positions(&self) -> bool {
        self.navigation
            .as_ref()
            .and_then(|c| c.remember_cursor_positions)
            .unwrap_or(true)
    }

    /// マウスジェスチャ（#1436）を有効にするか。**未設定は有効**。
    pub fn mouse_gestures_enabled(&self) -> bool {
        self.mouse_gestures
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// 一覧の項目上で右ボタンを押したときの既定動作（#1436）。**未設定・未知の値は
    /// [`GestureOnItems::Drag`]**（従来どおり右ドラッグを優先）。
    pub fn gesture_on_items(&self) -> GestureOnItems {
        match self
            .mouse_gestures
            .as_ref()
            .and_then(|c| c.on_items.as_deref())
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("gesture") => GestureOnItems::Gesture,
            _ => GestureOnItems::Drag,
        }
    }

    /// プレビューのファイル送り（#1408）でフォルダーの端まで送ったとき、隣のフォルダーへ
    /// 続けて閲覧するか。**未設定は無効**＝フォルダーの端で止まる（従来どおり）。
    ///
    /// on のとき、プレビューの送り（`preview-next` / `preview-prev`）はそれ以上ファイルが
    /// 無くなった端で隣のフォルダーへ移り、続きのファイルからカーソルとプレビューを再開する。
    pub fn preview_advance_across_folders(&self) -> bool {
        self.preview
            .as_ref()
            .and_then(|c| c.advance_across_folders)
            .unwrap_or(false)
    }

    /// スライドショー（#2015）の自動送りの間隔（秒）。**未設定は
    /// [`DEFAULT_SLIDESHOW_INTERVAL_SECS`]**。[`MIN_SLIDESHOW_INTERVAL_SECS`]〜
    /// [`MAX_SLIDESHOW_INTERVAL_SECS`] へクランプする。
    ///
    /// スライドショーの開始のたびに読む（実行中に config を書き換えても、次に開始するまでは
    /// 反映しない）。
    pub fn preview_slideshow_interval_secs(&self) -> u32 {
        let secs = self
            .preview
            .as_ref()
            .and_then(|c| c.slideshow_interval_secs)
            .unwrap_or(DEFAULT_SLIDESHOW_INTERVAL_SECS)
            .clamp(MIN_SLIDESHOW_INTERVAL_SECS, MAX_SLIDESHOW_INTERVAL_SECS);
        secs as u32
    }

    /// コピー / 複製後に宛先のアクセス権へ加える調整（#1583）。**未設定は既定＝現行挙動**。
    ///
    /// 綴りの解釈は [`crate::domain::acl::copy_acl_action`] が 1 か所で持つ。ここも
    /// [`move_acl_action`](Self::move_acl_action) も、その 1 本を呼ぶだけの窓口にしてある——
    /// 消費側（ジョブ投入）で綴りを読み直すと、片方だけが未知の値の倒し方を変えられる。
    pub fn copy_acl_action(&self) -> crate::domain::acl::AclAction {
        crate::domain::acl::copy_acl_action(
            self.file_operations
                .as_ref()
                .and_then(|c| c.copy_acl.as_deref()),
        )
    }

    /// 移動後に宛先のアクセス権へ加える調整（#1583）。規約は
    /// [`copy_acl_action`](Self::copy_acl_action) と同じ。
    pub fn move_acl_action(&self) -> crate::domain::acl::AclAction {
        crate::domain::acl::move_acl_action(
            self.file_operations
                .as_ref()
                .and_then(|c| c.move_acl.as_deref()),
        )
    }

    /// コピー / 移動でフォルダーの更新日時を出所のものへ揃えるか（#1486）。
    /// **未設定は無効＝現行挙動**（作られたフォルダーの更新日時は転送時刻になる）。
    pub fn preserve_dir_timestamps(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.preserve_dir_timestamps)
            .unwrap_or(false)
    }

    /// コピー後に出所と宛先を読み直して照合するか（#1387）。
    /// `None`/未設定は無効（既定・現行挙動＝照合しない）。
    pub fn verify_after_copy(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.verify_after_copy)
            .unwrap_or(false)
    }

    /// 移動で出所を消す前に出所と宛先を照合するか（#2621）。
    /// `None`/未設定は無効（既定・現行挙動＝照合しない）。
    pub fn verify_after_move(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.verify_after_move)
            .unwrap_or(false)
    }

    /// 無関係な宛先どうしのコピー / 移動 / 複製 / 圧縮 / 展開を並列に走らせるか（#1475）。
    /// `None`/未設定は無効（既定・現行挙動＝1 件ずつ直列）。
    pub fn parallel_transfers(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.parallel_transfers)
            .unwrap_or(false)
    }

    /// 仮想ごみ箱（#1434）の保持日数。未設定は 7 日、上限 3650 日にクランプ。**`0` は無効**
    /// （ごみ箱の無い保存先の削除は従来どおり恒久削除）。
    pub fn virtual_trash_days(&self) -> u32 {
        self.file_operations
            .as_ref()
            .and_then(|c| c.virtual_trash_days)
            .unwrap_or(DEFAULT_VIRTUAL_TRASH_DAYS)
            .min(MAX_VIRTUAL_TRASH_DAYS)
    }

    /// 仮想ごみ箱（#1434）へ退避する合計サイズの上限（バイト）。未設定は 1024 MiB。設定値（MiB）を
    /// 1〜1048576 にクランプしてから換算する。
    pub fn virtual_trash_max_bytes(&self) -> u64 {
        let mb = self
            .file_operations
            .as_ref()
            .and_then(|c| c.virtual_trash_max_mb)
            .unwrap_or(DEFAULT_VIRTUAL_TRASH_MAX_MB)
            .clamp(1, MAX_VIRTUAL_TRASH_MAX_MB);
        mb * 1024 * 1024
    }

    /// 永続操作ログ（#1449）の保持件数。未設定は 1000、上限 100000 にクランプ。**`0` は記録しない**。
    pub fn operation_log_max_entries(&self) -> usize {
        self.file_operations
            .as_ref()
            .and_then(|c| c.operation_log_max_entries)
            .unwrap_or(DEFAULT_OPERATION_LOG_MAX_ENTRIES)
            .min(MAX_OPERATION_LOG_MAX_ENTRIES) as usize
    }

    /// ジョブ完了・入力待ちのとき、窓が前面に無ければタスクバーのボタンを点滅するか（#2669）。
    /// `None`/未設定は無効（既定・現行挙動＝点滅しない）。
    pub fn attention_flash_taskbar(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.attention_flash_taskbar)
            .unwrap_or(false)
    }

    /// ジョブ完了・入力待ちのとき、窓が最小化されていたら元のサイズへ戻すか（#2669）。
    /// `None`/未設定は無効（既定・現行挙動＝最小化のまま）。
    pub fn attention_restore_minimized(&self) -> bool {
        self.file_operations
            .as_ref()
            .and_then(|c| c.attention_restore_minimized)
            .unwrap_or(false)
    }

    /// スマートペーストの名前書式（#1367）。未設定は `None`（検証は `smart_paste` 側）。
    pub fn paste_name_format(&self) -> Option<&str> {
        self.file_operations
            .as_ref()
            .and_then(|c| c.paste_name_format.as_deref())
    }

    /// クリップボード履歴（#1433）の保持世代数。未設定は既定 15、`0` は記録しない、上限 100。
    pub fn clipboard_history_size(&self) -> usize {
        self.file_operations
            .as_ref()
            .and_then(|c| c.clipboard_history_size)
            .map_or(DEFAULT_CLIPBOARD_HISTORY_SIZE, |n| {
                (n as usize).min(MAX_CLIPBOARD_HISTORY_SIZE)
            })
    }

    /// 集中複写 / 集中移動で所在を名前へ畳むときの区切り文字（#1479）。
    ///
    /// **反する綴りはすべて既定へ落ちる**——空・2 文字以上・ファイル名に使えない 1 文字
    /// （`/` `\` `:`）。ここで落とさなくても
    /// [`flatten_name`](crate::domain::file_system::TransferSource::with_flattened_name) が
    /// 畳んだ名前を実名として検査するので**転送が壊れることはない**が、そちらへ落ちると
    /// 「設定したのに名前が畳まれない」という分かりにくい形になる。設定の解釈で倒しておく。
    pub fn flatten_separator(&self) -> char {
        self.file_operations
            .as_ref()
            .and_then(|c| c.flatten_separator.as_deref())
            .and_then(|s| {
                let mut chars = s.chars();
                let first = chars.next()?;
                if chars.next().is_some() || !crate::domain::file_name::is_usable_in_name(first) {
                    log::warn!(
                        "file_operations.flatten_separator {s:?} はファイル名に使える 1 文字でないため既定 {:?} を使う",
                        crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR
                    );
                    return None;
                }
                Some(first)
            })
            .unwrap_or(crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR)
    }

    /// 無人モードの既定動作（#1448）。**未設定・`"off"`・未知の綴りはすべて `None`＝確認する**。
    ///
    /// 綴りの解釈は
    /// [`UnattendedPolicy::from_config_str`](crate::domain::job_ui::UnattendedPolicy::from_config_str)
    /// が持ち、ここはその窓口。ACL と同じく、消費側（ジョブ投入）で読み直させない。
    pub fn unattended_policy(&self) -> Option<crate::domain::job_ui::UnattendedPolicy> {
        crate::domain::job_ui::UnattendedPolicy::from_config_str(
            self.file_operations
                .as_ref()
                .and_then(|c| c.unattended.as_deref()),
        )
    }

    /// ネットワーク到達性プローブの予算（ミリ秒、#1376）。**未設定は 2500**、`0` は無効、
    /// それ以外は 100〜10000 へ丸める。読む場所はこの 1 か所。
    pub fn network_reachability_timeout_ms(&self) -> u32 {
        match self
            .network
            .as_ref()
            .and_then(|c| c.reachability_timeout_ms)
        {
            None => NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS,
            Some(0) => 0,
            Some(ms) => ms.clamp(
                NETWORK_REACHABILITY_TIMEOUT_MIN_MS,
                NETWORK_REACHABILITY_TIMEOUT_MAX_MS,
            ),
        }
    }

    /// 更新日時の比較で「同時刻」とみなす許容差（#1485）。**未設定は既定 2 秒**。
    ///
    /// クランプと `Some(0)`（＝厳密比較）の扱いは
    /// [`TimestampTolerance::from_config_secs`](crate::domain::timestamp_tolerance::TimestampTolerance::from_config_secs)
    /// が単独で持ち、ここには書かない（`unattended_policy` と同じ規約——**読む場所はこの 1 か所**）。
    pub fn timestamp_tolerance(&self) -> crate::domain::timestamp_tolerance::TimestampTolerance {
        crate::domain::timestamp_tolerance::TimestampTolerance::from_config_secs(
            self.file_operations
                .as_ref()
                .and_then(|c| c.timestamp_tolerance_secs),
        )
    }

    /// 操作確認ポリシー（#1484）。**セクションごと無い設定ファイルは全部既定＝現行挙動**。
    ///
    /// 解き方は [`ConfirmationPolicy::from_config`] が単独で持ち、ここには書かない
    /// （`unattended_policy` と同じ規約——**読む場所はこの 1 か所**）。
    ///
    /// [`ConfirmationPolicy::from_config`]: crate::domain::confirm_policy::ConfirmationPolicy::from_config
    pub fn confirmation_policy(&self) -> crate::domain::confirm_policy::ConfirmationPolicy {
        crate::domain::confirm_policy::ConfirmationPolicy::from_config(self)
    }

    /// タスクバーのジャンプリストに「最近」カテゴリを載せるか（#799）。**未設定は有効**
    /// （更新チェックと同じオプトアウト設定）。
    ///
    /// off にすると訪問履歴をジャンプリストへ出さない。ジャンプリストはユーザープロファイルに
    /// 永続化され、NextFiler を終了しても残るため、共有 PC で訪問先を残したくない場合の
    /// 逃げ道になる。off へ切り替えた時点で、既に公開済みの「最近」も次の再公開で消える
    /// （「ピン留め」はユーザーが明示的に登録したものなので残す）。
    pub fn jump_list_recent_enabled(&self) -> bool {
        self.jump_list
            .as_ref()
            .and_then(|c| c.recent_enabled)
            .unwrap_or(true)
    }

    /// 新規タブをホーム（`home://`, #681）で開くか（#1261）。**未設定は無効**＝カレント
    /// パスで開く（従来の挙動）。`"home"` 以外の値（未知の文字列を含む）はすべて既定へ倒す。
    pub fn new_tab_opens_home(&self) -> bool {
        self.window.new_tab_location.as_deref() == Some(NEW_TAB_LOCATION_HOME)
    }

    /// 「新しいタブで開く」（#1418）で、同じ場所のタブが既にあれば合流するか（#1712）。
    /// **未設定は無効**＝常に新規タブを作る（従来の挙動）。`"pane"` 以外の値（未知の文字列を
    /// 含む）はすべて既定へ倒す。
    ///
    /// 効くのは #1418 の入口（中クリック / コマンド `open-in-new-tab` / 一覧・ツリーの右クリック
    /// メニュー / パンくずセグメントの右クリックメニュー（#1714））だけで、`Ctrl+Insert` と
    /// タブバーの + （[`Self::new_tab_opens_home`] の経路）は
    /// 対象外。あちらは「いま居る場所をもう 1 枚開く」＝**アクティブタブ自身と必ず一致する**
    /// ので、合流させるとタブの複製ができなくなる。
    pub fn new_tab_finds_existing(&self) -> bool {
        self.window.new_tab_find_existing.as_deref() == Some(NEW_TAB_FIND_EXISTING_PANE)
    }

    /// 新規タブをタブ列のどこへ挿すか（#1994）。**未設定・未知の値はすべて既定**＝
    /// [`NewTabPosition::End`]（末尾＝現行挙動）へ倒す。綴りを解釈するのはここだけで、
    /// 下流（`Pane::add_tab_positioned`）は成立している値しか受け取らない。
    ///
    /// 効くのは**タブを新しく作る経路すべて**——`Ctrl+Insert` / タブバーの + / IPC（#487）/
    /// タブの複製（#1993）/ 「新しいタブで開く」（#1418）。[`Self::new_tab_finds_existing`] が
    /// 一部の入口だけを対象にしているのと違い、ここは「増えたタブがどこに現れるか」なので
    /// 入口で挙動を変えると同じ操作の結果が読めなくなる。
    ///
    /// **起動時のタブ復元だけは対象外**（[`WindowConfig::new_tab_position`] の解説）。
    pub fn new_tab_position(&self) -> NewTabPosition {
        match self.window.new_tab_position.as_deref() {
            Some(NEW_TAB_POSITION_ADJACENT) => NewTabPosition::Adjacent,
            _ => NewTabPosition::End,
        }
    }

    /// アクティブタブを閉じたあとにどのタブをアクティブにするか（#1992）。
    /// **未設定・未知の値はすべて既定**＝[`CloseTabFocus::Right`]（閉じた位置の次のタブ）へ
    /// 倒す。綴りを解釈するのはここだけで、下流（`tab_ops::next_active_after_close`）は
    /// 成立している値しか受け取らない。
    pub fn close_tab_focus(&self) -> CloseTabFocus {
        match self.window.close_tab_focus.as_deref() {
            Some(CLOSE_TAB_FOCUS_LEFT) => CloseTabFocus::Left,
            Some(CLOSE_TAB_FOCUS_FIRST) => CloseTabFocus::First,
            Some(CLOSE_TAB_FOCUS_LAST) => CloseTabFocus::Last,
            Some(CLOSE_TAB_FOCUS_RECENT) => CloseTabFocus::Recent,
            _ => CloseTabFocus::Right,
        }
    }

    /// 表示中のフォルダーが消えたときに、祖先へ移らずそのタブを閉じるか（#1991）。
    /// **未設定は無効**＝最寄りの既存の祖先へ移る（#552 からの現行挙動）。`"close-tab"` 以外の値
    /// （未知の文字列を含む）はすべて既定へ倒す。
    ///
    /// **これは「いつ畳むか」を変えない。** 判定（`PathPresence::Missing` だけを消滅とみなす・
    /// 自動更新の一時停止中は動かない・祖先が全滅なら何もしない）は
    /// [`DirWatcherController::apply_fallback`] が持ったままで、この設定が選ぶのは**動詞だけ**。
    /// とくに「祖先が全滅なら何もしない」がそのまま効くので、リムーバブルの取り外しや
    /// ネットワークドライブのマップ解除（#661）でタブが閉じることはない——祖先まで一緒に
    /// 消えるとフォールバック先が求まらないためで、閉じるための条件を別に設けていない。
    ///
    /// [`DirWatcherController::apply_fallback`]:
    ///     crate::presentation::windows::window_state::DirWatcherController
    pub fn closes_tab_when_folder_gone(&self) -> bool {
        self.watch
            .as_ref()
            .and_then(|w| w.on_folder_gone.as_deref())
            == Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB)
    }

    /// 起動時に開く場所（#1472）。**未設定・未知の値は前回のセッションを復元**＝現行挙動。
    ///
    /// 綴りの解釈をここ 1 か所に閉じてあるので、消費側（`WindowState::new` の起動時ペイン
    /// 構築）は [`StartupLocation`] の 3 分岐だけを見る。特に `"folder"` は**行き先が空でない
    /// ときだけ** [`StartupLocation::Folder`] になる——空のまま通すと、消費側が「行き先の無い
    /// 固定フォルダー」の倒し方をもう一度決めることになる。
    ///
    /// 行き先の実在は見ない。ネットワークドライブへ `Path::exists()` を掛けると起動が数十秒
    /// 固まる（#1198）ので、足切りは消費側が `path_probably_exists` で行う。
    pub fn startup_location(&self) -> StartupLocation<'_> {
        match self.window.startup_location.as_deref() {
            Some(STARTUP_LOCATION_HOME) => StartupLocation::Home,
            Some(STARTUP_LOCATION_FOLDER) => self
                .window
                .startup_folder
                .as_deref()
                .map(str::trim)
                .filter(|folder| !folder.is_empty())
                .map_or(StartupLocation::Restore, StartupLocation::Folder),
            _ => StartupLocation::Restore,
        }
    }

    /// 拡張子グループごとの色分け表示を行うか（#865）。**未設定は有効**（更新チェックと
    /// 同じオプトアウト設定で、Issue の「既定のグループ/色セットを内蔵し」に対応する）。
    pub fn file_colors_enabled(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// アイテム状態オーバーレイ（#479）を出すか。**未設定は有効**（色分け #865 と同じ
    /// オプトアウト設定）。
    ///
    /// 切ると色表が空になり、[`OverlayProvider`] への問い合わせ自体も起こさない。バッジを
    /// 消すだけでなく**走査ごと止める**のは、状態の取得が外部プロセスの起動やネットワーク
    /// I/O を伴うため——出さない値のために毎回フォルダーを走査する理由が無い。
    ///
    /// [`OverlayProvider`]: crate::application::overlay_provider::OverlayProvider
    pub fn overlays_enabled(&self) -> bool {
        self.overlays
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// ファイルタグ（#641 / #1317）を使うか。**未設定は有効**（オーバーレイ #479 と同じ
    /// オプトアウト設定）。
    ///
    /// 切ると色表が空になり、行のバッジもタグ列の値も出なくなる。付与そのもの
    /// （`tags.toml` の内容）は消さない——設定を戻せばそのまま元どおり出る。
    pub fn tags_enabled(&self) -> bool {
        self.tags.as_ref().and_then(|c| c.enabled).unwrap_or(true)
    }

    /// 非アクティブペインへ被せる地色ベールの不透明度（0〜255, #1429）。**0 は減光しない**。
    ///
    /// **未設定は 0**＝オプトイン。`dim_inactive = true` のときだけ
    /// [`inactive_opacity`](PaneConfig::inactive_opacity) から
    /// `255 * (100 - 不透明度%) / 100` を返す。不透明度は
    /// [`MIN_INACTIVE_PANE_OPACITY`]〜100 へクランプするので、設定を書き間違えても
    /// 中身が読めなくなるほど暗くはならない。
    ///
    /// ハイコントラストの判定はここでは行わない（配色の話は presentation 層が持つ）。
    /// 呼び出し側（`LayoutController::apply_theme_all`）が HC なら 0 へ落とす。
    pub fn inactive_pane_dim_alpha(&self) -> u8 {
        let Some(panes) = self.panes.as_ref() else {
            return 0;
        };
        if !panes.dim_inactive.unwrap_or(false) {
            return 0;
        }
        let opacity = panes
            .inactive_opacity
            .unwrap_or(DEFAULT_INACTIVE_PANE_OPACITY)
            .clamp(MIN_INACTIVE_PANE_OPACITY, 100);
        ((255 * (100 - opacity)) / 100) as u8
    }

    /// 隠し属性の項目を淡色にするか（#865）。**未設定は有効**（Explorer 準拠）。
    /// [`file_colors_enabled`](Self::file_colors_enabled) とは独立に効く。
    pub fn dim_hidden_files(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.dim_hidden)
            .unwrap_or(true)
    }

    /// 指定テーマでの色の上書き（#865）。「グループ名 → `"#RRGGBB"`」。未設定なら空を返す。
    ///
    /// 値の妥当性（グループ名が実在するか・色が読めるか）はここでは判定しない。壊れた 1 行で
    /// 他のグループまで落とさないよう、解釈は読み手が項目ごとに行う。
    pub fn file_color_overrides(&self, dark: bool) -> &BTreeMap<String, String> {
        static EMPTY: std::sync::LazyLock<BTreeMap<String, String>> =
            std::sync::LazyLock::new(BTreeMap::new);
        self.file_colors
            .as_ref()
            .and_then(|c| {
                if dark {
                    c.dark.as_ref()
                } else {
                    c.light.as_ref()
                }
            })
            .unwrap_or(&EMPTY)
    }

    /// 偽装を狙って組まれた名前（#1372）を警告色で出すか。**未設定は有効**。
    ///
    /// [`file_colors_enabled`](Self::file_colors_enabled) から独立しており、拡張子別の
    /// 色分けを切っても警告は残る（誤実行の防止が目的で、装飾の ON/OFF に従属させない）。
    /// ハイコントラスト中に出さないのは色分けと同じ（判定は `FileColorTable::build`）。
    pub fn warn_suspicious_names(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.warn_suspicious_names)
            .unwrap_or(true)
    }

    /// 指定テーマでの警告色の上書き（#1372）。未設定なら `None`（内蔵既定を使う）。
    ///
    /// [`file_color_overrides`](Self::file_color_overrides) と同じく、綴りの妥当性は
    /// ここでは判定しない。読めない色は読み手が既定へ倒す。
    pub fn suspicious_name_color(&self, dark: bool) -> Option<&str> {
        self.file_colors
            .as_ref()
            .and_then(|c| {
                if dark {
                    c.suspicious_dark.as_ref()
                } else {
                    c.suspicious_light.as_ref()
                }
            })
            .map(String::as_str)
    }

    /// 更新日時を経過時間の帯ごとに色分けするか（#1416）。**未設定は無効**（オプトイン）。
    ///
    /// [`file_colors_enabled`](Self::file_colors_enabled) から独立に効く。色が乗る列が
    /// 別（拡張子色は名前列・こちらは更新日時列）で、片方を切ったからもう片方も切る、
    /// という関係が無いため。ハイコントラスト中に出さないのは他の色分けと同じ
    /// （判定は `FileColorTable::build`）。
    pub fn modified_age_colors_enabled(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.age_colors)
            .unwrap_or(false)
    }

    /// 指定テーマでの経過時間の色の上書き（#1416）。「帯の名前 → `"#RRGGBB"`」。未設定なら空。
    ///
    /// [`file_color_overrides`](Self::file_color_overrides) と同じく、綴りの妥当性
    /// （帯の名前が実在するか・色が読めるか）はここでは判定しない。壊れた 1 行で他の帯まで
    /// 落とさないよう、解釈は読み手が項目ごとに行う。
    pub fn modified_age_color_overrides(&self, dark: bool) -> &BTreeMap<String, String> {
        static EMPTY: std::sync::LazyLock<BTreeMap<String, String>> =
            std::sync::LazyLock::new(BTreeMap::new);
        self.file_colors
            .as_ref()
            .and_then(|c| {
                if dark {
                    c.age_dark.as_ref()
                } else {
                    c.age_light.as_ref()
                }
            })
            .unwrap_or(&EMPTY)
    }

    /// 属性による名前の色分けを行うか（#1438）。**未設定は無効**（オプトイン）。
    ///
    /// [`file_colors_enabled`](Self::file_colors_enabled) から独立に効く。切っても拡張子別の
    /// 色分けは残り、逆に拡張子別を切っても属性色は出る（`dim_hidden` と同じ独立性）。
    pub fn attribute_colors_enabled(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.attribute_colors)
            .unwrap_or(false)
    }

    /// 属性による色分けの規則（#1438）。**並びが評価順**。未設定なら空を返す。
    ///
    /// `None`＝「書いていない」で内蔵既定の規則を使い、`Some(&[])`＝「空の表を書いた」で
    /// 規則が 1 つも無い。**両者を潰さない**のは、空の表を書いた利用者に既定の規則が
    /// 戻ってくるのが説明の付かない挙動だから。既定を混ぜるかどうかの判断は読み手
    /// （`FileColorTable::build`）が行う。
    pub fn attribute_color_rules(&self) -> Option<&[AttributeRuleConfig]> {
        self.file_colors
            .as_ref()
            .and_then(|c| c.attribute_rules.as_deref())
    }

    /// 作成日時列にも経過時間の色分けを行うか（#1438）。**未設定は無効**（オプトイン）。
    ///
    /// [`modified_age_colors_enabled`](Self::modified_age_colors_enabled) とは独立に効く。
    /// 色表（`age_light` / `age_dark`）は両者で共用する。
    pub fn created_age_colors_enabled(&self) -> bool {
        self.file_colors
            .as_ref()
            .and_then(|c| c.created_age_colors)
            .unwrap_or(false)
    }

    /// 登録済みビューアーのコマンドライン前置き（#855）。未登録なら `None`。
    ///
    /// #1384 以降は [`viewer_rules`](Self::viewer_rules) のどれにも一致しなかったときの
    /// **フォールバック**でもある。どちらを使うかの判定は
    /// [`ViewerDispatch`](crate::application::viewer_rules::ViewerDispatch) が持つ。
    ///
    /// **空白のみの値は未登録として扱う**。設定ダイアログの入力欄を空にした結果は
    /// `Some("")` として保存されるため（書き出し側で `None` へ畳むと「消したのに残る」に
    /// なる）、判定はここへ寄せて 1 か所にする。前後の空白は落とすが、間の空白は
    /// 引数の区切りなのでそのまま残す。
    pub fn viewer_command(&self) -> Option<&str> {
        self.viewer
            .as_ref()
            .and_then(|c| c.command.as_deref())
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }

    /// 拡張子パターン別のビューアー振り分け（#1384）。**登録順のまま**返す（＝評価順）。
    ///
    /// **パターンか前置きを欠く行は落とす**。設定ダイアログは打ちかけの登録もそのまま保存できる
    /// ので、「起動先を決められない行が振り分けに効く」のを防ぐ判定はここへ寄せて 1 か所にする
    /// （`user_commands` と同じ方針）。
    pub fn viewer_rules(&self) -> Vec<&LaunchRuleConfig> {
        self.viewer
            .as_ref()
            .and_then(|c| c.rules.as_deref())
            .unwrap_or_default()
            .iter()
            .filter(|rule| rule.is_runnable())
            .collect()
    }

    /// `X` / Enter で開くアプリの拡張子別振り分け（#1358）。**登録順のまま**返す（＝評価順）。
    ///
    /// **パターンか前置きを欠く行は落とす**。理由は [`viewer_rules`](Self::viewer_rules) と
    /// 同じで、判定を読み出し側の 1 か所へ寄せてある。
    ///
    /// ビューアー側と違い、どれにも一致しなかったときのフォールバックは設定に無い——落ちる先は
    /// Windows の関連付け（`ShellActionFileSystem::execute`）そのものである。
    pub fn open_rules(&self) -> Vec<&LaunchRuleConfig> {
        self.open_rules
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|rule| rule.is_runnable())
            .collect()
    }

    /// 明示指定されたエディターのコマンドライン前置き（#1490）。未指定なら `None`
    /// （＝`E` は Windows の `edit` 動詞へ回る）。
    ///
    /// 空白のみを未指定へ畳む理由は [`viewer_command`](Self::viewer_command) と同じ。
    pub fn editor_command(&self) -> Option<&str> {
        self.editor
            .as_ref()
            .and_then(|c| c.command.as_deref())
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }

    /// 明示指定された差分ツールのコマンドライン前置き（#1382）。未指定なら `None`
    /// （＝検出した WinMerge を使う）。空白のみを未指定へ畳む規約は
    /// [`editor_command`](Self::editor_command) と同じ。
    pub fn diff_command(&self) -> Option<&str> {
        self.diff
            .as_ref()
            .and_then(|c| c.command.as_deref())
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }

    /// 複数選択したまま `E` を押したときの動作（#1490）。未設定・未知の値は既定
    /// （[`EditorMultiple::Focused`]）。
    ///
    /// **`Together` を `Separate` へ畳むのはここではない。** 畳めるかどうかは
    /// [`editor_command`](Self::editor_command) の有無で決まるが、設定パネルは「利用者が
    /// 選んだ値」をそのまま出し入れする必要がある——ここで畳むと、明示指定を消して開き直した
    /// だけでコンボボックスの選択が黙って別の値へ変わる。畳むのは起動の判定側（`edit_action`）。
    pub fn editor_multiple(&self) -> EditorMultiple {
        EditorMultiple::from_config_value(self.editor.as_ref().and_then(|c| c.multiple.as_deref()))
    }

    /// `E` が起動する前に確認ダイアログを出す対象件数の下限（#1490 / #1371）。
    /// `0` は「確認しない」。
    ///
    /// 上限を [`MAX_LAUNCH_CONFIRM_THRESHOLD`] でクランプするのは、負値や桁違いの値を
    /// 書かれてもこのキーだけで吸収するため（`AppConfig` 全体を既定へ落とさない）。
    pub fn editor_confirm_threshold(&self) -> usize {
        let raw = self
            .editor
            .as_ref()
            .and_then(|c| c.confirm_threshold)
            .unwrap_or(DEFAULT_LAUNCH_CONFIRM_THRESHOLD);
        raw.clamp(0, MAX_LAUNCH_CONFIRM_THRESHOLD) as usize
    }

    /// ランチャーに出せるユーザー定義外部コマンド（#867）。登録順のまま返す。
    ///
    /// **実行できない登録（[`UserCommandConfig::is_runnable`]）は落とす**——表示名を欠く、
    /// 実行ファイルと内蔵コマンドの列（#1536）の両方を欠くか両方を持つ。設定ダイアログは編集途中の空欄も
    /// そのまま保存できる（打ちかけの登録を消さない）ので、「選べない項目がランチャーに
    /// 並ぶ」のを防ぐ判定はここへ寄せて 1 か所にする（`viewer_command` と同じ方針）。
    pub fn user_commands(&self) -> Vec<&UserCommandConfig> {
        self.user_commands
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|entry| entry.is_runnable())
            .collect()
    }

    /// ユーザーコマンドが起動する前に確認ダイアログを出す**起動回数**の下限
    /// （#1345 / #1371）。`0` は「確認しない」。
    ///
    /// 数えるのが対象の件数ではなく**起動回数**なのは、この関門が守るのが「N 個のプロセスが
    /// 一斉に立ち上がる」事故だからである。`$MF`（1 プロセスへ N 引数）は件数が伸びても
    /// プロセスは 1 つで、事故の形が別——そちらへ関門を掛けるかは #1371 で「趣旨が違うので
    /// 別 Issue」と判断済みなので、ここでは掛けない。
    ///
    /// 上限を [`MAX_LAUNCH_CONFIRM_THRESHOLD`] でクランプするのは `[editor]` と同じ理由
    /// （負値や桁違いの値をこのキーだけで吸収し、`AppConfig` 全体を既定へ落とさない）。
    pub fn user_command_confirm_threshold(&self) -> usize {
        let raw = self
            .user_command
            .as_ref()
            .and_then(|c| c.confirm_threshold)
            .unwrap_or(DEFAULT_LAUNCH_CONFIRM_THRESHOLD);
        raw.clamp(0, MAX_LAUNCH_CONFIRM_THRESHOLD) as usize
    }

    /// 圧縮ダイアログの初期選択に使う形式（#866）。未設定・未知の値は既定（ZIP）へ倒す。
    pub fn last_compress_format(&self) -> ArchiveFormat {
        self.last_compress_format
            .as_deref()
            .and_then(ArchiveFormat::from_config_key)
            .unwrap_or_default()
    }

    /// 圧縮ダイアログの初期選択に使う圧縮レベル（#1454）。未設定・未知の値は既定（標準）へ倒す。
    ///
    /// 返すのは**そのまま選べるとは限らない**レベルである。形式によって選択肢が違う
    /// （[`ArchiveFormat::compression_levels`]）ので、実際に選ばせるレベルへ寄せるのは
    /// ダイアログ側（[`ArchiveFormat::nearest_level`]）の仕事。
    pub fn last_compress_level(&self) -> CompressionLevel {
        self.last_compress_level
            .as_deref()
            .and_then(CompressionLevel::from_config_key)
            .unwrap_or_default()
    }

    /// 展開ダイアログの「単一フォルダーの階層を作らない」の初期状態（#1364）。未設定は偽。
    pub fn last_extract_skip_single_root(&self) -> bool {
        self.last_extract_skip_single_root.unwrap_or(false)
    }

    /// 新規フォルダー作成ダイアログの「作成後にこのフォルダーを開く」の初期状態（#1483）。
    /// 未設定は偽（＝作った場所に留まる。従来どおり）。
    pub fn last_create_dir_enter_created(&self) -> bool {
        self.last_create_dir_enter_created.unwrap_or(false)
    }

    /// 前回の更新チェック時刻（RFC 3339）。未チェックなら `None`。
    pub fn update_check_last_checked(&self) -> Option<&str> {
        self.update_check
            .as_ref()
            .and_then(|c| c.last_checked.as_deref())
    }

    /// 更新チェックの実施時刻を記録する（RFC 3339）。**問い合わせの前に**呼び、保存する
    /// こと。オフラインやレート制限で失敗しても次のチェックまで間隔を空けるため。
    pub fn set_update_check_last_checked(&mut self, timestamp: String) {
        self.update_check
            .get_or_insert_with(UpdateCheckConfig::default)
            .last_checked = Some(timestamp);
    }

    /// `canonical_url`（`VirtualPath::to_canonical_url()`）のフォルダー個別ビュー設定を返す（#478）。
    /// 未登録なら `None`。
    ///
    /// 照合は完全一致を優先し、無ければ [`location_match_key`]（#2302）で大小を畳んで一致する
    /// 既存キーを探す。保存キーの綴りそのものは変えない。大小違いの旧キーが複数あって完全一致が
    /// 無いときは、`BTreeMap` のキー順で最初のものを返す。
    pub fn folder_view(&self, canonical_url: &str) -> Option<&ViewProperties> {
        let views = self.folder_views.as_ref()?;
        if let Some(props) = views.get(canonical_url) {
            return Some(props);
        }
        let query_key = location_match_key(canonical_url);
        views
            .iter()
            .find(|(key, _)| location_match_key(key) == query_key)
            .map(|(_, props)| props)
    }

    /// `canonical_url` のフォルダー個別ビュー設定エントリを書き込み用に返す（#2302）。
    ///
    /// 完全一致キーがあればそれをそのまま返す。無ければ `location_match_key` で一致する
    /// 既存キー（大小違いの旧綴り）をすべて取り除き、中身を 1 件へまとめたうえで、今の綴りの
    /// `canonical_url` を新しいキーとして入れ直す。一致が無ければ既定値で新規作成する。
    /// 完全一致キーがあっても、他に大小違いのキーが残っていれば取り除く（完全一致側の中身は
    /// 保持する）。
    fn folder_view_entry(&mut self, canonical_url: String) -> &mut ViewProperties {
        let views = self.folder_views.get_or_insert_with(BTreeMap::new);
        let query_key = location_match_key(&canonical_url);
        if views.contains_key(&canonical_url) {
            let stale_keys: Vec<String> = views
                .keys()
                .filter(|key| **key != canonical_url && location_match_key(key) == query_key)
                .cloned()
                .collect();
            for key in stale_keys {
                views.remove(&key);
            }
            return views
                .get_mut(&canonical_url)
                .expect("just checked contains_key");
        }

        let stale_keys: Vec<String> = views
            .keys()
            .filter(|key| location_match_key(key) == query_key)
            .cloned()
            .collect();
        let mut inherited = None;
        for key in stale_keys {
            let props = views.remove(&key);
            if inherited.is_none() {
                inherited = props;
            }
        }
        views.insert(canonical_url.clone(), inherited.unwrap_or_default());
        views.get_mut(&canonical_url).expect("just inserted")
    }

    /// ソートを階層フォールバックで解決する（#478）: フォルダー個別 → グローバル既定。
    /// どちらにも `sort_role` が無ければ `None`（呼び出し側でハードコード既定を使う）。
    /// `sort_role` と `sort_descending` は独立にフォールバックし、role のみ保存された古い
    /// エントリでは descending は既定（昇順）になる。副キー（`sort_then`、#1462）は
    /// `sort_role` を取った階層と同じ側から組で取る（フォルダー個別に `sort_role` があれば
    /// そのフォルダーの `sort_then`、無ければ＝副キー無し。フォルダーに無ければ既定側の組）。
    ///
    /// 返す `sort_role` は文字列（"name" 等）。呼び出し側（application/presentation 層）で
    /// `SortRole::from_config_str` により enum へ変換する。
    pub fn resolved_sort(&self, canonical_url: &str) -> Option<(String, bool, Vec<String>)> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        let (role, then_source) = match folder.and_then(|p| p.sort_role.clone()) {
            Some(role) => (role, folder),
            None => (defaults.and_then(|p| p.sort_role.clone())?, defaults),
        };
        let then = then_source
            .and_then(|p| p.sort_then.clone())
            .unwrap_or_default();
        let descending = folder
            .and_then(|p| p.sort_descending)
            .or_else(|| defaults.and_then(|p| p.sort_descending))
            .unwrap_or(false);
        Some((role, descending, then))
    }

    /// `canonical_url` のフォルダー個別ビュー設定へソート（`role`, `descending`, 副キー）を upsert する（#478）。
    /// 既存エントリがあればソート 3 フィールドのみ更新し、他フィールド（将来項目）は保持する。
    /// 無ければ新規エントリを追加する。
    /// `then` は副キー（[`ViewProperties::sort_then`]）。空ならキーごと消す（`None`）。
    pub fn set_folder_sort(
        &mut self,
        canonical_url: String,
        role: String,
        descending: bool,
        then: Vec<String>,
    ) {
        let entry = self.folder_view_entry(canonical_url);
        entry.sort_role = Some(role);
        entry.sort_descending = Some(descending);
        entry.sort_then = if then.is_empty() { None } else { Some(then) };
    }

    /// 表示モードを階層フォールバックで解決する（#535）: フォルダー個別 → グローバル既定。
    /// どちらにも `view_mode` が無ければ `None`（呼び出し側でハードコード既定＝詳細表示を使う）。
    ///
    /// 返す `view_mode` は文字列（"details" / "grid"）。呼び出し側（presentation 層）で
    /// `ViewMode::from_config_str` により enum へ変換する。
    pub fn resolved_view_mode(&self, canonical_url: &str) -> Option<String> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.view_mode.clone())
            .or_else(|| defaults.and_then(|p| p.view_mode.clone()))
    }

    /// `canonical_url` のフォルダー個別ビュー設定へ表示モード（`mode`）を upsert する（#535）。
    /// 既存エントリがあれば `view_mode` のみ更新し、他フィールド（ソート等）は保持する。
    /// 無ければ新規エントリを追加する。
    pub fn set_folder_view_mode(&mut self, canonical_url: String, mode: String) {
        let entry = self.folder_view_entry(canonical_url);
        entry.view_mode = Some(mode);
    }

    /// グリッドのアイコンサイズ段を階層フォールバックで解決する（#883）: フォルダー個別 →
    /// グローバル既定。どちらにも `icon_size` が無ければ `None`（呼び出し側でハードコード既定＝
    /// 中サイズを使う）。
    ///
    /// 返す値は文字列（"medium" / "large" / "extra-large"）。呼び出し側（presentation 層）で
    /// `IconSize::from_config_str` により enum へ変換する。未知の文字列は変換側で `None` へ落ち、
    /// 既定サイズへフォールバックする。
    pub fn resolved_icon_size(&self, canonical_url: &str) -> Option<String> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.icon_size.clone())
            .or_else(|| defaults.and_then(|p| p.icon_size.clone()))
    }

    /// `canonical_url` のフォルダー個別ビュー設定へアイコンサイズ段（`size`）を upsert する（#883）。
    /// 既存エントリがあれば `icon_size` のみ更新し、他フィールド（ソート・view_mode 等）は保持する。
    /// 無ければ新規エントリを追加する。
    pub fn set_folder_icon_size(&mut self, canonical_url: String, size: String) {
        let entry = self.folder_view_entry(canonical_url);
        entry.icon_size = Some(size);
    }

    /// グループ表示の基準を階層フォールバックで解決する（#880）: フォルダー個別 → グローバル既定。
    /// どちらにも `group_role` が無ければ `None`（＝グループ化しない）。
    ///
    /// 返す値は `sort_role` と同じ文字列（"name" / "size" / "modified" / "type"）で、呼び出し側
    /// （presentation 層）が `SortRole::from_config_str` で enum へ変換する。未知の文字列は
    /// 変換側で `None` へ落ち、グループ化なしへフォールバックする。
    pub fn resolved_group_role(&self, canonical_url: &str) -> Option<String> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.group_role.clone())
            .or_else(|| defaults.and_then(|p| p.group_role.clone()))
    }

    /// `canonical_url` のフォルダー個別ビュー設定へグループ表示の基準を upsert する（#880）。
    /// `role` が `None` のときは「グループ化しない」を明示的に保存する（キーを消すと、グローバル
    /// 既定でグループ化しているフォルダーで解除が効かない）。他フィールドは保持する。
    pub fn set_folder_group_role(&mut self, canonical_url: String, role: Option<String>) {
        let entry = self.folder_view_entry(canonical_url);
        entry.group_role = role.or_else(|| Some(GROUP_ROLE_NONE.to_string()));
    }

    /// 隠しファイル表示を階層フォールバックで解決する（#835）: フォルダー個別 → グローバル既定。
    /// どちらにも `show_hidden` が無ければ `None`（呼び出し側でハードコード既定＝非表示 false を使う）。
    pub fn resolved_show_hidden(&self, canonical_url: &str) -> Option<bool> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.show_hidden)
            .or_else(|| defaults.and_then(|p| p.show_hidden))
    }

    /// `canonical_url` のフォルダー個別ビュー設定へ隠しファイル表示（`show`）を upsert する（#835）。
    /// 既存エントリがあれば `show_hidden` のみ更新し、他フィールド（ソート・view_mode 等）は保持する。
    /// 無ければ新規エントリを追加する。
    pub fn set_folder_show_hidden(&mut self, canonical_url: String, show: bool) {
        let entry = self.folder_view_entry(canonical_url);
        entry.show_hidden = Some(show);
    }

    /// 表示する列（可視カラム）を階層フォールバックで解決する（#836）: フォルダー個別 →
    /// グローバル既定。どちらにも `visible_columns` が無ければ `None`（呼び出し側で既定の可視集合
    /// ＝`columns::default_columns()` を使う）。
    ///
    /// 返す列名は文字列（"name" / "size" / "type" / "modified" / "status"）。呼び出し側
    /// （presentation 層）で `columns::column_by_config_str` により `ColumnId` へ変換する。
    pub fn resolved_visible_columns(&self, canonical_url: &str) -> Option<Vec<String>> {
        let folder = self.folder_view(canonical_url);
        let defaults = self.view_defaults.as_ref();
        folder
            .and_then(|p| p.visible_columns.clone())
            .or_else(|| defaults.and_then(|p| p.visible_columns.clone()))
    }

    /// `canonical_url` のフォルダー個別ビュー設定へ表示する列（`columns`）を upsert する（#836）。
    /// 既存エントリがあれば `visible_columns` のみ更新し、他フィールド（ソート・view_mode 等）は
    /// 保持する。無ければ新規エントリを追加する。
    pub fn set_folder_visible_columns(&mut self, canonical_url: String, columns: Vec<String>) {
        let entry = self.folder_view_entry(canonical_url);
        entry.visible_columns = Some(columns);
    }

    /// 列幅（列名 → 幅px）を階層フォールバックで解決する（#834）: グローバル既定にフォルダー個別を
    /// **列単位で**オーバーレイする。これにより「このフォルダーだけ名前列を広く、他は既定」といった
    /// 列ごとのフォールバックになる（返したマップに無い列は呼び出し側でハードコード既定へ落ちる）。
    /// どちらにも `column_widths` が無ければ `None`。
    pub fn resolved_column_widths(&self, canonical_url: &str) -> Option<BTreeMap<String, i32>> {
        let folder = self
            .folder_view(canonical_url)
            .and_then(|p| p.column_widths.clone());
        let defaults = self
            .view_defaults
            .as_ref()
            .and_then(|p| p.column_widths.clone());
        match (defaults, folder) {
            (None, None) => None,
            (defaults, folder) => {
                let mut merged = defaults.unwrap_or_default();
                if let Some(folder) = folder {
                    merged.extend(folder);
                }
                Some(merged)
            }
        }
    }

    /// `canonical_url` のフォルダー個別ビュー設定へ列幅（`widths`: 列名 → 幅px）を upsert する（#834）。
    /// 既存の `column_widths` があれば与えた列だけ上書きし（他の列・他フィールドは保持）、無ければ
    /// 新規に作る。幅は 96dpi 基準の論理 px（呼び出し側が DPI 換算前に戻して渡す）。
    pub fn set_folder_column_widths(
        &mut self,
        canonical_url: String,
        widths: BTreeMap<String, i32>,
    ) {
        let entry = self.folder_view_entry(canonical_url);
        entry
            .column_widths
            .get_or_insert_with(BTreeMap::new)
            .extend(widths);
    }

    /// `canonical_url` の実効ビュー設定を、フォルダー個別 → グローバル既定の順で解決して
    /// `ViewProperties` に合成する（#485）。ハードコード既定は挟まず、どちらにも無い項目は
    /// `None` のまま（＝そのフォルダーがハードコード既定へ落ちている項目は `None`）。
    ///
    /// サブツリー一括適用で「開始フォルダーの現在の見え方」をスナップショットし、子孫へ
    /// 転写するために使う。各項目は既存の `resolved_*` を再利用して解決する
    /// （`column_widths` は列単位オーバーレイ、他は folder→defaults フォールバック）。
    pub fn resolved_view_properties(&self, canonical_url: &str) -> ViewProperties {
        let (sort_role, sort_descending, sort_then) = match self.resolved_sort(canonical_url) {
            Some((role, descending, then)) => (
                Some(role),
                Some(descending),
                (!then.is_empty()).then_some(then),
            ),
            None => (None, None, None),
        };
        ViewProperties {
            view_mode: self.resolved_view_mode(canonical_url),
            sort_role,
            sort_descending,
            sort_then,
            show_hidden: self.resolved_show_hidden(canonical_url),
            visible_columns: self.resolved_visible_columns(canonical_url),
            column_widths: self.resolved_column_widths(canonical_url),
            icon_size: self.resolved_icon_size(canonical_url),
            group_role: self.resolved_group_role(canonical_url),
        }
    }

    /// `canonical_url` のフォルダー個別ビュー設定を `props` で**全置換**する（#485）。
    /// サブツリー一括適用（`ApplyViewPropsJob` 相当）で、開始フォルダー以下の各フォルダーを
    /// スナップショットに揃える。項目単位で他フィールドを保持する `set_folder_*` の部分 upsert と
    /// 異なり、エントリ全体を置き換える（開始フォルダーで未設定＝`None` の項目は子孫でも `None` にし、
    /// 同じ上位フォールバックへ揃えて subtree を一様にする）。無ければ新規エントリを作る。
    pub fn apply_view_properties_to(&mut self, canonical_url: String, props: &ViewProperties) {
        self.apply_view_properties_to_many(std::iter::once(canonical_url), props);
    }

    /// [`Self::apply_view_properties_to`] の複数件版（#2302）。サブツリー一括適用は子孫
    /// フォルダー数ぶん `canonical_url` を持つため、都度 `folder_views` 全体を走査する
    /// `apply_view_properties_to` の繰り返しは O(N²) になる。既存キーの照合キー索引を最初に
    /// 1 回だけ作り、各 `canonical_url` について索引で一致する既存キー（大小違いの旧綴りを
    /// 含む）をすべて取り除いてから今の綴りで入れ直すことで、全体を O(N+M) に抑える。
    pub fn apply_view_properties_to_many(
        &mut self,
        canonical_urls: impl IntoIterator<Item = String>,
        props: &ViewProperties,
    ) {
        let views = self.folder_views.get_or_insert_with(BTreeMap::new);
        let mut index: HashMap<String, Vec<String>> = HashMap::new();
        for key in views.keys() {
            index
                .entry(location_match_key(key))
                .or_default()
                .push(key.clone());
        }

        for url in canonical_urls {
            let query_key = location_match_key(&url);
            if let Some(existing_keys) = index.remove(&query_key) {
                for key in existing_keys {
                    views.remove(&key);
                }
            }
            views.insert(url.clone(), props.clone());
            index.insert(query_key, vec![url]);
        }
    }

    /// `canonical_url` のフォルダー個別ビュー設定を**エントリごと捨てる**（#1492）。実際に消えたら
    /// `true`、元から無ければ `false`（呼び出し側が「戻すものが無かった」を利用者へ返せるように）。
    ///
    /// 項目ごとに `None` を書き戻す（`set_folder_*` の逆）のではなくエントリを消すのは、
    /// `ViewProperties` の各項目が 3 状態（キー無し＝上位へフォールバック / 値 / `group_role` の
    /// 番兵 [`GROUP_ROLE_NONE`]）を持つため。「グループ化しない」を明示保存した状態から既定へ
    /// 戻すには、番兵を消す＝キーごと落とす以外にない。
    ///
    /// 空になった `folder_views` は `None` へ畳む。`pinned_folders` と違い「未 seed」と「全消し」を
    /// 区別しない（未登録フォルダーは [`view_defaults`](Self::view_defaults) へ落ちるだけで、
    /// 再 seed の対象が無い）ので、空テーブルを書き残す意味がない。
    ///
    /// 消すのは指定したフォルダーの 1 エントリだけで、他のフォルダーとグローバル既定
    /// （`view_defaults`）には触らない——戻す先が既定そのものなので、既定を巻き込んだら
    /// 「戻す」にならない。
    ///
    /// 大小違いの旧綴りキー（`location_match_key`、#2302）が残っていれば、それらも合わせて
    /// すべて消す。1 件でも消えれば `true`。
    pub fn clear_folder_view(&mut self, canonical_url: &str) -> bool {
        let Some(views) = self.folder_views.as_mut() else {
            return false;
        };
        let stale_keys: Vec<String> = views
            .keys()
            .filter(|key| same_location(key, canonical_url))
            .cloned()
            .collect();
        let removed = !stale_keys.is_empty();
        for key in stale_keys {
            views.remove(&key);
        }
        if views.is_empty() {
            self.folder_views = None;
        }
        removed
    }
}

/// フォルダーごとに記憶する最後のカーソル位置（#1405）。
///
/// `name` は選択していた項目名、`index` は一覧内の行 index、`scroll_offset` はスクロール位置。
/// `index` / `scroll_offset` は `Option`（フィールド属性の `#[serde(default)]` で欠損時 `None`）
/// ——ビュー実装によっては取得できない値があるため、無理に 0 へ倒さない。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct SavedCursorPosition {
    pub name: String,
    #[serde(default)]
    pub index: Option<i32>,
    #[serde(default)]
    pub scroll_offset: Option<i32>,
}

/// ナビゲーション履歴とアドレスバーの入力履歴（`[history]` セクション）。
///
/// `#[serde(default)]` はセクションを部分的に書いても他のフィールドが既定になるだけで済ませる
/// ため（#1289）。`history` だけ書いて `current_index` を省いた設定ファイルでも
/// `AppConfig` 全体が既定へ落ちない。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct HistoryConfig {
    pub history: Vec<String>,
    pub current_index: usize,
    pub input_history: Vec<String>,
    /// 除外してコピー / 移動（#1406）の入力履歴。先頭が最新、最大 20 件
    /// （`FileOperationController::push_exclude_history`）。
    pub exclude_patterns: Vec<String>,
    /// ドライブごとの最終訪問ディレクトリ（#1350）。キーは大文字1文字のドライブ文字
    /// （例: `"C"`）、値は表示形パス（例: `"C:\\Windows"`）。ドライブバーからの入場
    /// （`drive_entry_target`）がここを参照し、末尾に訪れた場所へ戻す。
    pub drive_last_dirs: std::collections::BTreeMap<String, String>,
    /// フォルダーごとの最後のカーソル位置（#1405）。キーは `VirtualPath::to_canonical_url()`。
    /// ここに書き出すのは保存時に開いているタブの場所のぶんだけ（`LayoutController::save_config`
    /// が `HistoryManager::cursor_positions_for` で絞って入れる。`to_config` は空を返す）
    /// ——メモリ上の LRU（最大 256 件）全体は書かない。起動時はここを LRU の初期値として読む。
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub cursor_positions: std::collections::BTreeMap<String, SavedCursorPosition>,
}

/// 配色とフォントの設定（`[theme]` セクション）。
///
/// `#[serde(default)]` は `mode` を省いて `font_size` だけ書いた設定ファイルで
/// `AppConfig` 全体が既定へ落ちるのを防ぐため（#1289）。`mode` の既定は空文字だが、
/// 解決側（`ThemeMode::from`）が未知の文字列を `System` へ倒すので、
/// `[theme]` セクションごと無い場合と同じ挙動になる。
///
/// [`backdrop`](Self::backdrop) / [`animations`](Self::animations) も同じ規約で、
/// 既定（空文字）と未知の値はどちらも `"auto"`＝**現行どおりの自動判定**になる（#1421）。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct ThemeConfig {
    pub mode: String, // "system", "light", "dark"
    pub font_family: Option<String>,
    pub font_size: Option<i32>,
    /// 半透明のシステムバックドロップ（メインウィンドウの Mica #822 と、ポップアップメニューの
    /// Acrylic #853）を張るか。`"auto"`（既定）か `"off"`。
    ///
    /// `"off"` は**張れるのに張らない**という手動の逃げ道で、描画不具合・低スペック環境・
    /// リモートデスクトップ等を想定する。`"auto"` でもハイコントラストと非対応 OS では
    /// 自動的に無効になる（`docs/dev/specs/ui/theme.md` §2.5.2 / §2.7）。
    pub backdrop: String,
    /// アプリ内のアニメーション（hover のフェード #682 とタブのスピナー #679）を動かすか。
    /// `"auto"`（既定）か `"off"`。
    ///
    /// `"off"` は OS の「アニメーションを表示する」を変えずにアプリだけ止めるための指定。
    /// `"auto"` でもシステム設定（`SPI_GETCLIENTAREAANIMATION`）とハイコントラストでは
    /// 自動的に止まる（同 §5.5.5）。
    pub animations: String,
    /// 詳細（List）表示で 1 行おきに帯を敷くか（#1430）。**既定はオフ**（オプトイン）。
    ///
    /// 型が `Option<bool>` ではなく素の `bool` なのは、`skip_serializing_if` を持たない
    /// このセクションでは**必ず書き出される**ため。オンからオフへ戻したときにキーごと消えて
    /// 旧 `true` が生き残る事故（#1429 が `Some(false)` を明示的に書いて避けているもの）が、
    /// 型の側で起こり得なくなる。
    pub alternating_rows: bool,
    /// 交互行色の帯をライトテーマで上書きする色（`"#RRGGBB"`）。`None` はトークンからの導出色。
    ///
    /// 色を文字列で持つのは [`AppConfig::file_colors`] と同じ理由——型で持つと綴り 1 つの
    /// 誤りで `AppConfig` 全体のデシリアライズが失敗し、設定がまるごと既定へ戻る。読めない値は
    /// **そのキーだけ**を捨てて導出色へ落ちる。
    pub alternating_row_light: Option<String>,
    /// 交互行色の帯をダークテーマで上書きする色（`"#RRGGBB"`）。形式は
    /// [`alternating_row_light`](Self::alternating_row_light) と同じ。
    pub alternating_row_dark: Option<String>,
}

/// 描画効果の手動制御（#1421）で「無効」を意味する唯一の綴り。
const EFFECT_OFF: &str = "off";

/// 描画効果を許すか。`"off"`（大小文字は無視）だけが無効で、空文字・`"auto"`・未知の値は
/// すべて自動判定へ倒す。
///
/// **綴りをここ 1 か所に閉じる。** 判定を消費側へ配ると、`backdrop` と `animations` で
/// 受け付ける綴りが少しずつずれていく。
fn effect_allowed(value: &str) -> bool {
    !value.eq_ignore_ascii_case(EFFECT_OFF)
}

impl ThemeConfig {
    /// 半透明のシステムバックドロップを張ってよいか（#1421）。
    ///
    /// ここが真でも、ハイコントラストと非対応 OS では実際には張らない。手動の `"off"` だけを
    /// 表し、自動判定は [`Theme`](crate::presentation::theme::Theme) 側が持つ。
    pub fn backdrop_allowed(&self) -> bool {
        effect_allowed(&self.backdrop)
    }

    /// アプリ内アニメーションを動かしてよいか（#1421）。
    ///
    /// ここが真でも、システム設定（`SPI_GETCLIENTAREAANIMATION`）とハイコントラストでは止まる。
    pub fn animations_allowed(&self) -> bool {
        effect_allowed(&self.animations)
    }
}

/// 起動時の更新チェック設定（#803）。`[update_check]` セクション。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct UpdateCheckConfig {
    /// チェックを行うか。`None`/未設定は**有効**（既定オン）。`false` で完全に停止し、
    /// 通信も行わない。
    #[serde(default)]
    pub enabled: Option<bool>,
    /// 最後にチェックを試みた時刻（RFC 3339）。24 時間の間隔判定に使い、アプリが
    /// 書き換える。成否ではなく「試みた」時刻なので、オフラインでも更新される。
    #[serde(default)]
    pub last_checked: Option<String>,
}

/// 常駐運用の設定（#1441）。`[resident]` セクション。
///
/// スタートアップ登録（Windows サインイン時の自動起動）はここに持たない。
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` の値の有無が真実で、
/// 設定パネルが [`crate::infrastructure::startup_registration`] 経由で直接読み書きする。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ResidentConfig {
    /// ×ボタンと最小化でウィンドウを閉じずタスクトレイへ格納し、トレイアイコンを出すか。
    /// `None`/未設定は**無効**（既定オフ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray: Option<bool>,
    /// 前面化するグローバルホットキーの chord 文字列（`[keybindings]` と同じ書式、
    /// `Ctrl` / `Alt`（＋`Shift`）+ キー名）。未設定・空文字列なら登録しない。解釈と検証は
    /// 上位層が行い、ここは文字列を持つだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
}

/// 拡張子別の色分け表示（#865）。`[file_colors]` セクション。
///
/// 色は `"#RRGGBB"` の文字列で保持し、グループ名は [`FileTypeGroup::as_str`] の綴り
/// （`executable` / `archive` / `image` / `video` / `audio` / `document`）をキーにする。
///
/// **enum も色も文字列で持つ**のは、未知のグループ名や壊れた色を 1 つ書いただけで
/// `AppConfig` 全体のデシリアライズが失敗し、`ConfigRepository::load` が**設定をまるごと
/// 既定へ戻して**しまうため（`last_compress_format` と同じ理由）。解釈できない項目は
/// 読み手側が個別に無視し、他のグループの色と無関係な設定はそのまま生き残る。
///
/// [`FileTypeGroup::as_str`]: crate::domain::file_type_group::FileTypeGroup::as_str
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct FileColorConfig {
    /// 拡張子グループごとに文字色を変えるか。`None`/未設定は**有効**（既定オン）。
    /// `false` にすると [`light`](Self::light) / [`dark`](Self::dark) の上書きも含めて
    /// 一切適用せず、テーマ既定の文字色一律に戻る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// 隠し属性（`FILE_ATTRIBUTE_HIDDEN`）の項目を淡色にするか。`None`/未設定は**有効**
    /// （既定オン。Explorer 準拠）。[`enabled`](Self::enabled) とは独立で、色分けを切っても
    /// 淡色表示だけ残せる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_hidden: Option<bool>,
    /// ライトテーマでの色の上書き。「グループ名 → `"#RRGGBB"`」。書いたグループだけが
    /// 内蔵既定を置き換える（未記載のグループは既定のまま）。
    ///
    /// BTreeMap でキー順を安定させ TOML 差分を抑える（`folder_views` と同じ理由）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<BTreeMap<String, String>>,
    /// ダークテーマでの色の上書き。形式は [`light`](Self::light) と同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark: Option<BTreeMap<String, String>>,
    /// 偽装を狙って組まれた名前（#1372）を警告色で表示するか。`None`/未設定は**有効**。
    ///
    /// [`enabled`](Self::enabled) とは独立に効く。色分けは見た目の好みだが、こちらは
    /// **誤実行を防ぐための表示**で、装飾を切ったことの巻き添えで黙らせてよいものではない
    /// （[`dim_hidden`](Self::dim_hidden) が `enabled` から独立しているのと同じ形）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_suspicious_names: Option<bool>,
    /// 警告色をライトテーマで上書きする（`"#RRGGBB"`）。`None` は内蔵既定。
    ///
    /// [`light`](Self::light) のマップに混ぜないのは、あちらのキーが
    /// [`FileTypeGroup::as_str`] の綴りに限られ、未知のキーを「無視して警告を出す」規約に
    /// なっているため。拡張子グループでないものを同じ名前空間へ入れると、その規約と衝突する。
    ///
    /// [`FileTypeGroup::as_str`]: crate::domain::file_type_group::FileTypeGroup::as_str
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspicious_light: Option<String>,
    /// 警告色をダークテーマで上書きする。形式は [`suspicious_light`](Self::suspicious_light) と同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspicious_dark: Option<String>,
    /// 更新日時を経過時間の帯ごとに色分けするか（#1416）。`None`/未設定は**無効**。
    ///
    /// この 1 つだけ既定が「無効」なのは、対象が**全ファイル**だから——拡張子色分けは
    /// 該当する種別だけ、偽装名の警告は稀な名前だけに付くのに対し、経過時間はどの行にも
    /// 必ず 1 つ当てはまる。既定で入れると一覧の見た目が全行変わってしまうため、
    /// Issue の指定どおりオプトインにする。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_colors: Option<bool>,
    /// 経過時間の帯ごとの色をライトテーマで上書きする。「帯の名前 → `"#RRGGBB"`」。
    ///
    /// 帯の名前は `day` / `week` / `month` / `older`（`AgeBand::as_str`）。
    /// [`light`](Self::light) のマップに混ぜないのは、あちらのキーが
    /// [`FileTypeGroup::as_str`] の綴りに限られるため（`suspicious_light` と同じ理由）。
    ///
    /// [`FileTypeGroup::as_str`]: crate::domain::file_type_group::FileTypeGroup::as_str
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_light: Option<BTreeMap<String, String>>,
    /// 経過時間の帯ごとの色をダークテーマで上書きする。形式は [`age_light`](Self::age_light) と同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_dark: Option<BTreeMap<String, String>>,
    /// 属性（読み取り専用・システム等）による名前の色分けを行うか（#1438）。`None`/未設定は
    /// **無効**（オプトイン）。
    ///
    /// [`age_colors`](Self::age_colors) と同じく既定を無効にしてあるが、理由は別。こちらは
    /// **名前列で拡張子グループの色を上書きする**ので、既定で入れると「この色は種別を表す」
    /// という既存の読み方が黙って変わる。切り替えたのが利用者自身なら、色の意味が増えた
    /// ことを知っている。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute_colors: Option<bool>,
    /// 属性による色分けの規則（#1438）。**並びが評価順**で、最初に当たった規則の色を使う。
    ///
    /// **書いたら内蔵既定を丸ごと置き換える**（1 行だけ足すことはできない）。順序が意味を
    /// 持つ表なので、内蔵既定へ継ぎ足す形にすると「足した行がどこへ入るか」を利用者が
    /// 決められない——`[[open_rules]]` が並びをそのまま評価順にしているのと同じ判断。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute_rules: Option<Vec<AttributeRuleConfig>>,
    /// **作成日時列**にも経過時間の色分け（#1416 の帯）を行うか（#1438）。`None`/未設定は
    /// **無効**（オプトイン）。
    ///
    /// 色は [`age_light`](Self::age_light) / [`age_dark`](Self::age_dark) を更新日時列と
    /// **共用する**。帯の色は「新しい＝暖色・古い＝寒色」という 1 つの意味を表すもので、
    /// 列ごとに別の色表を持たせると同じ帯が列によって違う色になり、その意味が崩れる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_age_colors: Option<bool>,
}

/// 属性による色分けの規則 1 行（#1438）。`[[file_colors.attribute_rules]]`。
///
/// **属性名も色も文字列で持つ**のは [`FileColorConfig`] と同じ理由——未知の属性名や壊れた色を
/// 1 行書いただけで `AppConfig` 全体のデシリアライズが失敗し、設定がまるごと既定へ戻るのを
/// 避けるため。解釈できない行は読み手（`FileColorTable::build`）が**その行だけ**捨てる。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct AttributeRuleConfig {
    /// 対象の属性名。`readonly` / `hidden` / `system` / `archive` / `compressed` / `encrypted`
    /// （`FileAttrKind::as_str` の綴り）。欠けている行・未知の綴りの行は捨てる。
    ///
    /// **`archive` は「アーカイブ属性」**（`FILE_ATTRIBUTE_ARCHIVE`）であって、
    /// [`FileColorConfig::light`] のキーに書く `archive`（書庫グループ）とは別物。両者は
    /// 別のマップに属するのでキーとしては衝突しないが、同じ綴りが 2 つの意味を持つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr: Option<String>,
    /// ライトテーマで使う色（`"#RRGGBB"`）。`None` は内蔵既定の属性色。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<String>,
    /// ダークテーマで使う色。形式は [`light`](Self::light) と同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark: Option<String>,
}

/// アイテム状態オーバーレイ（#479）。`[overlays]` セクション。
///
/// 状態の提供元（[`OverlayProvider`]）は Git のように**外部プロセスやネットワークへ触る**ので、
/// 丸ごと止められる口を 1 つ用意する。個々のプロバイダーごとの切り替えは、プロバイダーが 2 つ以上に
/// なってから足す（今 1 つしか無い軸を先に分けても、設定が増えるだけで選べる幅は変わらない）。
///
/// [`OverlayProvider`]: crate::application::overlay_provider::OverlayProvider
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct OverlayConfig {
    /// 状態バッジを出すか。`None`/未設定は**有効**（既定オン）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ファイルタグ（#641 / #1317）の `[tags]` セクション。
///
/// タグの**定義と付与そのものは `config.toml` に置かない**。設定は終了時に全体を書き戻す
/// ため（#1289 / #1290）、件数が伸びる付与表を混ぜると、設定が既定へ落ちた 1 回で
/// タグまで巻き添えになる。実データは exe 隣の `tags.toml`
/// （[`TagRepository`](crate::infrastructure::tag_repository::TagRepository)）が持ち、
/// ここにあるのは表示の可否だけ。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct TagConfig {
    /// タグのバッジ・タグ列を出すか。`None`/未設定は**有効**（既定オン）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// migemo 対応インクリメンタルサーチ（#864）。`[migemo]` セクション。
///
/// **辞書は同梱しない。** C/Migemo の標準辞書は SKK 辞書から生成された GPL であり、
/// アプリは MIT（#1511）なので配布物へ含められない。そのため利用者が置いた辞書を
/// [`dict_path`](Self::dict_path) で指したときだけ有効になる。辞書の入手先は
/// `docs/dev/development/migemo_dictionary.md` を参照。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct MigemoConfig {
    /// migemo を使うか。`None`/未設定は**有効**（既定オン）。
    ///
    /// 辞書のパスを消さずに一時的に切りたい場合に使う。無効なら辞書は読み込まない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// 辞書ファイルのパス。`None`/未設定・空欄は「辞書なし」で、インクリメンタルサーチは
    /// 従来どおりの ASCII 前方一致で動く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dict_path: Option<String>,
}

impl MigemoConfig {
    /// migemo が有効か。未設定は有効扱い（既定オン）。
    ///
    /// 有効でも [`dict_path`](Self::dict_path) が無ければ何も起きない。「有効かどうか」と
    /// 「辞書があるかどうか」は別で、設定ダイアログはその 2 つを分けて見せる。
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }
}

/// インクリメンタルサーチの起動修飾キー（#1380）。`[incremental_search]` セクション。
///
/// 値は `Ctrl`/`Alt`/`Shift` の非空組み合わせ（大小無視・順不同・`Control` 別名可、
/// `[keybindings]` の chord 文字列と同じ修飾子トークン）か、割り当てなしを表す
/// `"none"`/`""`。**enum ではなく文字列で持つ**——綴りを間違えても、その値だけが既定へ
/// 落ちるだけで `AppConfig` 全体のデシリアライズを道連れにしない（#1446 と同じ理由）。
/// 解釈は
/// [`IncrementalSearchKeys::from_config`](crate::presentation::keyboard::binding::IncrementalSearchKeys::from_config)
/// が行う。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct IncrementalSearchConfig {
    /// 正方向（次候補）の起動修飾。`None`/未設定は既定 `Ctrl`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<String>,
    /// 逆方向（前候補）の起動修飾。`None`/未設定は既定 `Ctrl+Shift`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backward: Option<String>,
    /// 該当判定の方式（#1469）。`"prefix"`（既定、前方一致）か `"substring"`（部分一致）。
    /// **enum ではなく文字列で持つ**——理由は [`forward`](Self::forward) と同じ。
    /// 解釈は
    /// [`IncrementalMatchMode::from_config`](crate::application::incremental_matcher::IncrementalMatchMode::from_config)
    /// が行う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_mode: Option<String>,
}

/// `search://` の実行（#651）。`[search]` セクション。
///
/// `everything`: Everything が常駐していればローカルフォルダーの検索を索引で答えるか。
/// `None`/未設定は**有効**（Everything が無い環境では何も変わらない——索引が無ければ
/// 走査へ落ちる）。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct SearchConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub everything: Option<bool>,
}

impl SearchConfig {
    pub fn is_everything_enabled(&self) -> bool {
        self.everything.unwrap_or(true)
    }
}

/// 起動前に確認を挟む件数の既定値（件）。
///
/// 参考にした他ファイラーの閾値は As/R が 16 件、One Commander 3.108.0 が 10 件（#1371 の
/// 下見）。既定を低いほうへ寄せるのは、この関門が守るのが**取り消せない外部起動**だから——
/// 出過ぎる確認は `0` で消せるが、出なかった 30 プロセスは後から閉じるしかない。
///
/// **`[editor]`（#1490）と `[user_command]`（#1345）が同じ値を使う。** 守っているものが
/// 同じ（一度に起こす外部プロセス）なので、片方だけ別の既定にすると「`E` では訊かれたのに
/// ユーザーコマンドでは訊かれない」という説明の付かない差になる。
pub const DEFAULT_LAUNCH_CONFIRM_THRESHOLD: i64 = 10;
/// 起動前に確認を挟む件数の上限（件）。これ以上は「実質確認しない」と同義なので、
/// 桁違いの値を書かれてもここで頭打ちにする。
pub const MAX_LAUNCH_CONFIRM_THRESHOLD: i64 = 100_000;

/// [`PaneConfig::inactive_opacity`] の既定値（%）。
pub const DEFAULT_INACTIVE_PANE_OPACITY: i64 = 80;
/// [`PaneConfig::inactive_opacity`] の下限（%）。これより暗くはしない。
pub const MIN_INACTIVE_PANE_OPACITY: i64 = 50;

/// ペインの見せ方（#1429）。`[panes]` セクション。
///
/// 2 ペイン運用でどちらが操作対象かは、フォーカス枠と選択色の濃淡でしか分からない。
/// 非アクティブ側の中身を一律に減光する口をここへ置く（File Pilot の
/// `Inactive Panel Contents Opacity` 相当）。
///
/// **既定はオフ**。減光は「見えにくくする」方向の装飾なので、現行の見た目を変えずに
/// 済むオプトインにしてある。ハイコントラストでは設定に関わらず効かない
/// （`docs/dev/specs/ui/theme.md` §2.5.1 の「合成を通さない」規則）。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct PaneConfig {
    /// 非アクティブペインの中身を減光するか。`None`/未設定は**無効**（既定オフ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_inactive: Option<bool>,
    /// 減光後の不透明度（%）。`None`/未設定は [`DEFAULT_INACTIVE_PANE_OPACITY`]。
    /// [`MIN_INACTIVE_PANE_OPACITY`]〜100 へクランプする（100 は減光なしと同義）。
    /// [`dim_inactive`](Self::dim_inactive) が偽なら参照しない。
    ///
    /// 型が `u8` ではなく `i64`（＝TOML の整数そのもの）なのは、`-5` や `1000` を
    /// 書かれてもこのキーだけをクランプで吸収するため。狭い型にすると範囲外の 1 行で
    /// `AppConfig` 全体のデシリアライズが失敗し、`ConfigRepository::load` が**設定を
    /// まるごと既定へ戻して**しまう（`last_compress_format` と同じ理由）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_opacity: Option<i64>,
}

/// 閲覧専用アプリ（ビューアー）の登録（#855 / #1384）。`[viewer]` セクション。
///
/// # 振り分けの器を `[viewer]` に置く理由（#1384）
///
/// 拡張子別の振り分けは #1358 の「汎用の開くアプリテーブル」と重なるが、**`V` の開き先を
/// 決める場所はここ 1 か所**にする。`[viewer]`（`V`）と [`EditorConfig`]（`E`）が既に
/// コマンドごとに分かれている構造へ「`V` も参照する別テーブル」を足すと、どちらが勝つかを
/// 利用者もコードも毎回考えることになる。#1358 が扱うのは `X`/Enter 側
/// （[`AppConfig::open_rules`]）と [`UserCommandConfig`] の絞り込みで、共有するのは器ではなく
/// **ルールの型と照合器**（[`LaunchRuleConfig`] と
/// [`NameMatcher`](crate::domain::name_matcher::NameMatcher)）。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewerConfig {
    /// ビューアーを起動するコマンドラインの**前置き**。`None`/未設定・空白のみは「未登録」で、
    /// `V` を押しても起動せずトーストで知らせる。
    ///
    /// [`rules`](Self::rules) のどれにも一致しなかったときのフォールバックでもある（#1384）。
    ///
    /// 実行ファイルのパスだけでなく引数も書ける（例:
    /// `"C:\\Program Files\\Notepad++\\notepad++.exe" -multiInst`）。起動時はこの文字列を
    /// **そのまま**コマンドラインの先頭に置き、末尾へ引用符で囲んだ対象ファイルのパスを足す
    /// （[`external_app_launch`](crate::infrastructure::external_app_launch)）。したがって前置き側の
    /// 引用は利用者の責任で、パスに空白を含む実行ファイルは自分で `"` で囲む必要がある
    /// （設定ダイアログの「参照…」で選んだ場合は必要なら自動で囲む）。
    #[serde(default)]
    pub command: Option<String>,
    /// 拡張子パターン別の振り分け（#1384）。`[[viewer.rules]]` の**並びが評価順**で、先頭から
    /// 最初に一致した行の前置きで起動する。どれにも一致しなければ [`command`](Self::command) へ
    /// フォールバックする。
    ///
    /// 解釈（パターンの読み方・不完全な行の扱い・評価順）は
    /// [`ViewerDispatch`](crate::application::viewer_rules::ViewerDispatch) が単独で持つ。
    /// ここは生の値を運ぶだけで、`None`/未設定は「振り分けなし＝#1384 以前の挙動」を意味する
    /// （[`IconConfig`] と同じ方針）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<LaunchRuleConfig>>,
}

/// 起動の振り分け 1 件（#1384 / #1358 / #1919）。`[[viewer.rules]]` と `[[open_rules]]` の 1 要素。
///
/// 1 行が持つ開き先は **1 件とは限らない**（#1919）。`command` に続けて `commands` を書くと、
/// その行に一致したファイルは実行時に選択メニューで開き先を選ぶ。並びは
/// [`commands`](Self::commands) が 1 か所で組む。
///
/// **器は共有しないが、行の型は共有する。** `V` の開き先を決める場所（`[viewer]`）と `X` /
/// Enter の開き先を決める場所（`[[open_rules]]`）は別々でなければならない（[`ViewerConfig`]
/// の doc を参照）が、「どのパターンをどの前置きで開くか」という 1 行の形まで別にすると、
/// 同じ書き方が片方でしか通らない、という利用者に説明の付かない差が生まれる。型名に
/// `Viewer` を残さないのはそのためで、serde が見るキー（`patterns` / `command`）は
/// #1384 のまま変わらない。
///
/// パターンを欠く行と、**使える前置きが 1 件も無い行は実行対象から落とす**
/// （[`is_runnable`](Self::is_runnable)）。`command` の有無では見ない——`command` を空にして
/// `commands` にだけ書いた行も開き先を持っている（#1919）。
/// 設定ダイアログは打ちかけの登録もそのまま保存できる（編集途中の行を消さない）ので、
/// 「選べない登録が振り分けに効いてしまう」のを防ぐ判定は
/// [`AppConfig::viewer_rules`] / [`AppConfig::open_rules`] へ寄せて 1 か所にする
/// （[`UserCommandConfig`] と同じ方針）。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchRuleConfig {
    /// 対象のファイル名パターン（`*.log;*.txt`）。
    ///
    /// 読み方は**即時フィルター（`/`）と同一**——`*` / `?` を含めばファイル名全体に対する
    /// マスクで `;` 区切りの複数マスクが OR、含まなければ**書いたとおりの部分一致**になる
    /// （[`NameMatcher`](crate::domain::name_matcher::NameMatcher)）。
    /// ここだけ別の読み方にすると、同じ `img[0-9]?.txt` が絞り込みと振り分けで違う意味になる。
    ///
    /// **`;` が区切りとして効くのはマスクのときだけ。** `"log;txt"` は「`log` または `txt`」
    /// ではなく `log;txt` という並びの部分一致になり、事実上どのファイルにも当たらない。
    #[serde(default)]
    pub patterns: Option<String>,
    /// この行に一致したときに起動するコマンドラインの**前置き**。書き方は
    /// [`ViewerConfig::command`] と同一（引数付きで書ける／前置き側の引用は利用者の責任／
    /// 末尾へ引用符付きの対象パスが足される）。
    ///
    /// 2 件目以降は [`commands`](Self::commands) が持つ。**この欄は 1 つ目**で、
    /// 1 件しか登録しない行は #1358 のときとまったく同じ TOML になる。
    #[serde(default)]
    pub command: Option<String>,
    /// 同じ行に割り当てた **2 つ目以降**の前置き（#1919）。書き方は
    /// [`command`](Self::command) と同一。
    ///
    /// 2 件以上あるとき、その行に一致したファイルは**実行時に選択メニュー**で開き先を選ぶ
    /// （`X` / Enter / ダブルクリックも `V` も同じ）。並びがメニューの並びで、
    /// [`command`](Self::command) が常に先頭に来る。
    ///
    /// **`command` を置き換えるのではなく後ろへ続く。** どちらか一方だけを見る形にすると、
    /// 両方書いた行で片方が黙って無視される——「書いたのに効かない」を作らないため、
    /// 開き先の並びは [`commands`](Self::commands) が 1 か所で組む。
    ///
    /// 未設定と空配列は同じ意味（追加の開き先が無い）なので、書き出しではキーごと消す
    /// （[`is_blank_command_list`]）。**`Option::is_none` では足りない**——手で
    /// `commands = []` と書いた config を設定ダイアログで開いて保存すると、意味を持たない
    /// キーがそのまま残る。
    #[serde(default, skip_serializing_if = "is_blank_command_list")]
    pub commands: Option<Vec<String>>,
}

/// 書き出しで `commands` のキーごと省くか（#1919）。未設定と空配列のどちらも省く。
///
/// 空配列を省いてよいのは、この欄が**追加の開き先しか運ばない**ため。`[[open_rules]]` の
/// 配列そのもの（`AppConfig::open_rules`）を空で書き出すのとは事情が違う——あちらは
/// 「全部消した」と「一度も書いていない」を区別する必要があるが（キーごと消すと旧値が残る）、
/// こちらは行を丸ごと書き直すので、キーが無い＝追加の開き先が無い、で一意に読める。
fn is_blank_command_list(commands: &Option<Vec<String>>) -> bool {
    commands.as_ref().is_none_or(Vec::is_empty)
}

impl LaunchRuleConfig {
    /// 前後の空白を落としたパターン。空欄・空白のみは `None`。
    pub fn patterns(&self) -> Option<&str> {
        Self::non_empty(self.patterns.as_deref())
    }

    /// 前後の空白を落とした 1 つ目の前置き。空欄・空白のみは `None`。間の空白は引数の
    /// 区切りなので残す。
    ///
    /// 2 件目以降も含めた並びが要るときは [`commands`](Self::commands) を使うこと。
    pub fn command(&self) -> Option<&str> {
        Self::non_empty(self.command.as_deref())
    }

    /// この行が開ける先の**並び**（#1919）。[`command`](Self::command) が先頭で、
    /// [`commands`](Self::commands) フィールドの各要素がその後ろに続く。
    ///
    /// 空欄・空白のみの要素は落とす（`command` と同じ規約）ので、返るのは**使える前置き
    /// だけ**である。2 件以上なら実行時に選択メニューが出る、という判断はこの並びの長さで
    /// 決まる——空白だけの行を数えてしまうと「1 件しか書いていないのにメニューが出る」に
    /// なるため、除去はここ 1 か所で済ませる。
    pub fn commands(&self) -> Vec<&str> {
        self.command()
            .into_iter()
            .chain(
                self.commands
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|command| Self::non_empty(Some(command.as_str()))),
            )
            .collect()
    }

    /// この行を振り分けに使えるか（パターンと、使える前置きが 1 件以上あるか）。
    ///
    /// **`command` の有無では見ない。** 2 件目以降だけを書いた行（`command` を空にして
    /// `commands` に並べた形）も開き先を持っているので、落とすと「保存できたのに効かない」
    /// になる。
    pub fn is_runnable(&self) -> bool {
        self.patterns().is_some() && !self.commands().is_empty()
    }

    fn non_empty(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|v| !v.is_empty())
    }
}

/// 外部差分ツールの指定（#1382）。`[diff]` セクション。
///
/// [`EditorConfig`] と同じ「前置き 1 本」で、後ろへ左・右の絶対パスが 1 本ずつ引用されて
/// 足される（例: `command = '"C:\Program Files\WinMerge\WinMergeU.exe" /u /e'`）。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffConfig {
    /// 差分ツールを起動するコマンドラインの前置き。`None`/未設定・空白のみは「明示指定なし」
    /// （`diff_command` が畳む）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// `E`（編集）で開くエディターの明示指定と、複数選択時の扱い（#1490）。`[editor]` セクション。
///
/// # なぜ [`ViewerConfig`] と同じ「前置き 1 本」なのか
///
/// 引用の責任分界には 2 流儀ある——ビューアー（#855）は「前置きをそのまま置き、末尾のパスだけ
/// こちらが引用する」、ユーザーコマンド（#867）は「実行ファイルと引数を分けて持ち、引用は
/// すべてこちら持ち」。後者が要るのは**差し込み位置を利用者が決める**必要があるからで
/// （`-diff $F $O`）、エディターは末尾へ並べれば足りる。したがって前者を採る。
/// `V` と `E` で登録の書き方が違うほうが利用者には負担になる。
///
/// # 複数選択（[`multiple`](Self::multiple)）の既定が現状維持である理由
///
/// `E` は #1886 まで一貫して「カーソル行 1 件」で、チェックを付けたまま `E` を押す利用者は
/// カーソル行が開くつもりでいる。既定を変えると**設定を触っていない環境の挙動が黙って変わる**。
/// 複数選択は設定した利用者だけが到達する形にする。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorConfig {
    /// エディターを起動するコマンドラインの**前置き**。`None`/未設定・空白のみは「明示指定
    /// なし」で、`E` は従来どおり Windows の `edit` 動詞へ回る。
    ///
    /// 書き方は [`ViewerConfig::command`] と同一（引数付きで書ける／前置き側の引用は利用者の
    /// 責任／末尾へ引用符付きの対象パスが足される）。
    #[serde(default)]
    pub command: Option<String>,
    /// 複数選択したときの動作。`"focused"`（既定・カーソル行 1 件）/ `"together"`（チェック
    /// したすべてを 1 回の起動で開く）/ `"separate"`（1 件ずつ別々に開く）。未知の文字列は
    /// 既定へ倒す。
    ///
    /// **`"together"` は [`command`](Self::command) を明示指定したときだけ成立する。** `edit`
    /// 動詞（`ShellExecuteW`）は 1 回に 1 ファイルしか受け取らないので、明示指定が無ければ
    /// `"separate"` と同じ動作になる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiple: Option<String>,
    /// 対象がこの件数**以上**なら、起動する前に確認ダイアログを出す（#1371）。`None`/未設定は
    /// 既定 [`DEFAULT_LAUNCH_CONFIRM_THRESHOLD`]、`0` は「確認しない」。
    ///
    /// 数えるのは**対象の件数**で、起こすプロセス数ではない。`"together"` の 1 プロセスでも、
    /// 500 件を渡してしまえば事故であることに変わりはない。
    ///
    /// 型が `usize` ではなく `i64`（＝TOML の整数そのもの）なのは、`-5` を書かれても
    /// このキーだけをクランプで吸収するため（[`PaneConfig::inactive_opacity`] と同じ理由）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_threshold: Option<i64>,
}

/// ユーザー定義外部コマンド全体に掛かる設定（#1345）。`[user_command]` セクション。
///
/// 登録ごとの設定は [`UserCommandConfig`]（`[[user_commands]]` の要素）が持つ。こちらは
/// 「どの登録から起こしても同じように効く」ものだけを置く。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct UserCommandOptionsConfig {
    /// 起動がこの回数**以上**になるなら、起こす前に確認ダイアログを出す（#1345 / #1371）。
    /// `None`/未設定は既定 [`DEFAULT_LAUNCH_CONFIRM_THRESHOLD`]、`0` は「確認しない」。
    ///
    /// 型が `usize` ではなく `i64`（＝TOML の整数そのもの）なのは `[editor]` と同じ理由で、
    /// `-5` を書かれてもこのキーだけをクランプで吸収するため。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_threshold: Option<i64>,
}

/// 複数選択したまま `E` を押したときの動作（#1490）。[`EditorConfig::multiple`] の解釈済みの形。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorMultiple {
    /// カーソル行 1 件だけを開く（既定・#1886 までの挙動）。
    #[default]
    Focused,
    /// チェックしたすべてを**1 回の起動**で開く。明示指定のエディターが要る。
    Together,
    /// チェックしたすべてを**1 件ずつ別々に**開く。
    Separate,
}

impl EditorMultiple {
    /// `[editor] multiple` の文字列を解釈する。未知の値・未設定は既定（[`Focused`](Self::Focused)）。
    ///
    /// 解釈をここへ寄せるのは、設定パネル（コンボボックスの選択 ↔ 文字列）と実行側が
    /// **同じ表**を見るため。別々に書くと片方だけ綴りが変わったときに「設定したのに効かない」
    /// が静かに出る。
    pub fn from_config_value(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("together") => Self::Together,
            Some("separate") => Self::Separate,
            _ => Self::Focused,
        }
    }

    /// config へ書き出す文字列。[`from_config_value`](Self::from_config_value) の逆。
    pub fn as_config_value(self) -> &'static str {
        match self {
            Self::Focused => "focused",
            Self::Together => "together",
            Self::Separate => "separate",
        }
    }
}

/// 既定キーバインドの配列差を選ぶキーボード配列（#1529）。[`AppConfig::keyboard_layout`] の
/// 解釈済みの形。
///
/// 束縛テーブルは仮想キーコードで持つので、配列で変わるのは記号キーの刻印と位置だけ。
/// 既定表（`binding::BINDINGS`）は JIS 前提で、US ではその差分だけを載せ替える。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardLayout {
    /// 日本語（JIS）配列。既定表そのもの。JIS でも US でもない配列もここへ寄せる
    /// （既定表の挙動を変えない）。
    #[default]
    Jis,
    /// 英語（US / ANSI）配列。
    Us,
}

impl KeyboardLayout {
    /// `keyboard_layout` の文字列を解釈する。未知の値・未設定は [`Jis`](Self::Jis)。
    pub fn from_config_value(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("us") => Self::Us,
            _ => Self::Jis,
        }
    }

    /// config へ書き出す文字列。[`from_config_value`](Self::from_config_value) の逆。
    pub fn as_config_value(self) -> &'static str {
        match self {
            Self::Jis => "jis",
            Self::Us => "us",
        }
    }
}

/// 一括リネームの名前付きプリセット 1 件（#1452）。`[[batch_rename_presets]]` の 1 要素。
///
/// ダイアログの入力一式（操作の選択と、その操作のパラメーター全部）をそのまま持つ。
/// **操作ごとに別の型へ分けず 1 つの平らな構造体に入れる**——利用者が操作を切り替えながら
/// 詰めた値はどれも「そのプリセットの中身」で、呼び出したときに全部戻るのが期待どおりだから
/// である（置換のプリセットを呼んでから連番へ切り替えたときに連番欄が空になるのは驚きになる）。
///
/// **選択肢は enum ではなく文字列で持つ。** serde に enum を判定させると、綴りが 1 つ違う値や
/// 将来消えた選択肢が 1 個あるだけで `AppConfig` 全体のデシリアライズが落ち、既定へ落ちた
/// 設定が次の保存で原本を上書きする（#1446。`last_compress_format` と同じ理由）。読み替えと
/// 既定へのフォールバックは、この値を実際に使う一括リネームダイアログ側が持つ——どの綴りが
/// 有効かはダイアログの選択肢そのものなので、domain 側は文字列を預かるだけにする。
///
/// なお **[`MarkPatternPresetConfig`]（#1487）・[`SavedFilterConfig`]（#1451）とは器を共有しない。**
/// 3 者に共通するのは「名前」だけで、中身（この構造体 / パターン文字列＋スイッチ / 検索条件式）
/// は互いに無関係である。1 つの配列へ混ぜると片方のスキーマ変更が他方の読み込みを巻き込む
/// （上記 #1446 の面が広がる）。名前付き一覧の作法（空名は登録しない・同名は上書き・
/// 並び順は保存順）だけは 3 者で揃うので、2 つ目の要求（#1487）が来た時点で
/// [`named_presets`](crate::domain::named_presets) へ抽出した。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct BatchRenamePresetConfig {
    /// ドロップダウンに出す名前。空欄の登録は一覧に出さない（選べない項目になるため）。
    pub name: Option<String>,
    /// 名前テンプレート（`{name}` / `{counter}` などのトークンを含む文字列, #1386）。
    /// **有れば新形式**（名前・置換・桁揃え・大文字小文字を同時に掛ける合成モデル）、
    /// 無ければ旧形式として `operation` から読み替える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_template: Option<String>,
    /// 旧形式（#1386 以前）の操作の選択（`"replace"` / `"sequence"` / `"pad"` / `"case"`）。
    /// 読み込み専用で、保存では書かない。未設定・未知は置換扱い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    /// ルールを名前のどの範囲に当てるか（`"stem"` / `"full-name"`）。未設定・未知は `"stem"`
    /// （＝拡張子を対象に含めない）扱い。全操作共通のチェックボックスに対応する。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_scope: Option<String>,
    /// 置換の検索文字列。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// 置換の置換文字列。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    /// 検索文字列の解釈（`"fixed"` / `"wildcard"` / `"regex"`）。未設定・未知は `"fixed"` 扱い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_mode: Option<String>,
    /// 置換で大文字小文字を区別しないか。未設定は偽（＝区別する）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_case: Option<bool>,
    /// 旧形式（#1386 以前）の連番の接頭辞。読み込み専用で、保存では書かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_prefix: Option<String>,
    /// 旧形式（#1386 以前）の連番の接尾辞。読み込み専用で、保存では書かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_suffix: Option<String>,
    /// 連番の開始値。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_start: Option<u64>,
    /// 連番の増分。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_step: Option<u64>,
    /// 連番のゼロ埋め桁数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_width: Option<u64>,
    /// 桁揃えの段を有効にするか（#1386）。未設定は偽。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_enabled: Option<bool>,
    /// 桁揃えの幅をバッチ内の最大桁に自動追従させるか。未設定は真（＝自動）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_auto: Option<bool>,
    /// 桁揃えの固定桁数（`pad_auto` が偽のときだけ使う）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_width: Option<u64>,
    /// 桁揃えの対象（`"all"` / `"first"` / `"last"` / `"nth"`）。未設定・未知は `"all"` 扱い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_target: Option<String>,
    /// `pad_target = "nth"` のときの n（**1 始まり**）。他の対象では使わない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_nth: Option<u64>,
    /// 大文字小文字変換の種類（`"none"`（変えない）/ `"upper"` / `"lower"` / `"title"`）。
    /// 新形式では未設定・未知は `"none"` 扱い。旧形式（`operation = "case"`）では未設定・未知は
    /// `"upper"` 扱い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_mode: Option<String>,
}

impl NamedPreset for BatchRenamePresetConfig {
    fn preset_name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
    fn set_preset_name(&mut self, name: String) {
        self.name = Some(name);
    }
}

/// パターンマークの名前付きプリセット 1 件（#1487）。`[[mark_pattern_presets]]` の 1 要素。
///
/// 中身は `G` の入力欄へ打つのと同じ**生の 1 行**（スイッチ込み）。解析結果を分解して持たない
/// のは、書式を足したときに config 側のスキーマを追いかけずに済むからで、書き方の妥当性は
/// 呼び出したときに [`MarkPatternSpec`] が判定する——**設定に書けること**と**実行できること**を
/// 分けておけば、書式が読めない登録があっても一覧そのものは開ける。
///
/// 器を [`BatchRenamePresetConfig`] と共有しない理由はそちらの注記を参照。名前の扱い
/// （空名は登録しない・同名は上書き・並び順は保存順）だけは
/// [`named_presets`](crate::domain::named_presets) で共通化してある。
///
/// [`MarkPatternSpec`]: crate::application::mark_pattern::MarkPatternSpec
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct MarkPatternPresetConfig {
    /// ポップアップに出す名前。空欄の登録は出さない（選べない項目になるため）。
    pub name: Option<String>,
    /// 適用するパターン 1 行（`-D *.txt` / `m/^img\d+/` など）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

impl MarkPatternPresetConfig {
    /// 入力欄へ入れる 1 行（未設定は空文字）。
    pub fn pattern(&self) -> &str {
        self.pattern.as_deref().unwrap_or_default()
    }
}

impl NamedPreset for MarkPatternPresetConfig {
    fn preset_name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
    fn set_preset_name(&mut self, name: String) {
        self.name = Some(name);
    }
}

/// 保存可能フィルターの名前付きプリセット 1 件（#1451）。`[[saved_filters]]` の 1 要素。
///
/// 中身は即時フィルター／検索と**同じトークン文法の生の 1 行**（`docs/dev/specs/features.md`
/// §3）。解析結果を分解して持たないのは [`MarkPatternPresetConfig`] と同じ理由——書式を足した
/// ときに config 側のスキーマを追いかけずに済み、書式が読めない登録が 1 つあっても一覧そのもの
/// は開ける。書式の妥当性は呼び出したときに `ItemCondition` / `SearchQuery` が判定する。
///
/// 器を [`BatchRenamePresetConfig`] / [`MarkPatternPresetConfig`] と共有しない理由は
/// [`BatchRenamePresetConfig`] の注記を参照。名前の扱い（空名は登録しない・同名は上書き・
/// 並び順は保存順）だけは [`named_presets`](crate::domain::named_presets) で共通化してある。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct SavedFilterConfig {
    /// 一覧に出す名前。空欄の登録は出さない（選べない項目になるため）。
    pub name: Option<String>,
    /// 適用する条件式 1 行（`*.jpg size:>=1MB after:2026-01-01` など）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

impl SavedFilterConfig {
    /// 入力欄へ入れる条件式（未設定は空文字）。
    pub fn query(&self) -> &str {
        self.query.as_deref().unwrap_or_default()
    }
}

impl NamedPreset for SavedFilterConfig {
    fn preset_name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
    fn set_preset_name(&mut self, name: String) {
        self.name = Some(name);
    }
}

/// ユーザー定義外部コマンド 1 件の登録（#867）。`[[user_commands]]` の 1 要素。
///
/// ビューアー（[`ViewerConfig`]）が「前置きの文字列 1 本」なのに対し、こちらは実行ファイルと
/// 引数を分けて持つ。引数はマクロ（`$F` / `$MF` …）で対象ファイルを差し込むテンプレートで、
/// **どこに差し込むか**を利用者が決められる必要があるため（`-diff $F $O` のように末尾とは
/// 限らない）。引用は組み立て側（[`user_command_launch`]）が行うので、テンプレートに
/// `"` を書く必要はない。
///
/// [`user_command_launch`]: crate::infrastructure::user_command_launch
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct UserCommandConfig {
    /// ランチャーに出す表示名。空欄の登録は一覧に出さない（選べない項目になるため）。
    #[serde(default)]
    pub name: Option<String>,
    /// コマンドパレット（`:`）と `[keybindings]` から名指しするための英単語名（#1344）。
    ///
    /// 未設定・空欄なら従来どおり `Shift+X` のランチャー専用で、パレットにもキー割当にも
    /// 出てこない（既存の設定を無変更のまま動かすため、必須にはしない）。
    ///
    /// 採否の判定はここではなく
    /// [`command_registry::user_entries`](crate::presentation::command_registry::user_entries)
    /// が行う——語形の規約も内蔵コマンドとの衝突検査も、内蔵側の語空間を知らないと
    /// 決められないため。domain が持つのは文字列そのものだけである。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// 実行ファイルのパス（`C:\tools\diff.exe`）または PATH 上の名前（`notepad.exe`）。
    /// 空白を含んでいても利用者が引用する必要はない——組み立て側が 1 引数として囲む。
    /// [`steps`](Self::steps)（#1536）とはどちらか一方だけを書く。
    #[serde(default)]
    pub program: Option<String>,
    /// 引数テンプレート（[`user_command`](crate::domain::user_command) のマクロが使える）。
    /// 未設定・空欄は「引数なし」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// 作業ディレクトリのテンプレート。未設定・空欄は NextFiler と同じ（＝指定しない）。
    /// 対象は絶対パスで渡るので、通常は指定しなくても動く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// この登録を出す対象のファイル名パターン（#1358）。未設定・空欄なら**常に出す**
    /// （＝#1358 以前の挙動）。
    ///
    /// 読み方は [`LaunchRuleConfig::patterns`] と同一（`NameMatcher`）。Issue の原案は
    /// `extensions = ["png", "jpg"]` という拡張子の配列だったが、**名前の絞り込みの書き方を
    /// アプリ内で 1 つに保つ**ためにこちらへ揃えた——同じ `img[0-9]?.txt` が即時フィルターと
    /// 振り分けとランチャーで違う意味を持つのを避ける。
    ///
    /// **絞り込みが効くのは候補を並べる場所だけ**（`Shift+X` のランチャーと `context_menus` の
    /// 右クリックメニュー）。エイリアスやキー割当で名指しした起動は絞り込まない——利用者が
    /// その登録を名指ししている以上、対象の名前で黙って無反応にするほうが説明が付かない。
    ///
    /// [`when`](Self::when) とは別欄で **AND**（両方を書けば両方を満たす対象にしか出ない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<String>,
    /// この登録を出す対象を絞る項目条件（#1736）。未設定・空欄なら**常に出す**。
    ///
    /// [`ItemCondition`](crate::application::item_condition::ItemCondition) の検索トークン文法
    /// （`type:image` / `size:>1MB` / `attr:hidden` / 日付 / 名前マスク）で書く。
    /// [`patterns`](Self::patterns)（#1358、`NameMatcher` 単体）とは**別欄で AND**——
    /// `patterns` は名前だけの軽い絞り込み、こちらはメタデータまで含む条件式で、
    /// アプリ内に条件を書く言語を増やさないため既存の `ItemCondition` へ揃えた（#1474）。
    ///
    /// 対象は `$MF` と同じ集合で、[`patterns`](Self::patterns)（押した項目 1 件の名前）とは
    /// 違う——ランチャー・一覧の右クリックはチェック項目（無ければカーソル行）の**全件**が
    /// 一致したときだけ出す。ツリー・タブは押したノードが指す場所を「名前＋フォルダー」として
    /// 照合し、サイズ・日付・属性を含む条件の登録はそこには出さない（実体を読まないため）。
    /// 対象の無い場所（一覧の余白）には出さない。
    ///
    /// 解析は掲載を判定するときに行い、打ち間違えた `when` 1 つのために `config.toml` 全体を
    /// 落とさない（#1446）。**読めない値（`content:` / `tag:` などしか書いていない等、
    /// `ItemCondition` が空になる）は絞り込みなしとして扱う**——`patterns` の空白のみと同じ
    /// 寛容さで、直す手掛かりが無くなる事故を避ける。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// この登録を出す右クリックメニュー（#1440）。`["item", "background"]` のように書く。
    ///
    /// 未設定・空配列なら従来どおり `Shift+X` のランチャー専用で、右クリックメニューには
    /// 出てこない（既存の設定を無変更のまま動かすため）。
    ///
    /// **`Vec<ContextMenuScope>` ではなく文字列の列で持つ。** serde に判定させると綴りを 1 つ
    /// 間違えただけで `config.toml` 全体の解析が落ち、既定へ落ちた設定が次の保存で原本を
    /// 上書きする（#1446）。読み替えは
    /// [`parse_context_menus`](crate::domain::user_command::parse_context_menus) が行い、
    /// 未知の綴りだけを落とす。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_menus: Option<Vec<String>>,
    /// チェック項目 1 件ごとに 1 回ずつ起動する（#1345）。未設定・`false` は従来どおり
    /// **1 回だけ**起動する（`$MF` は 1 プロセスへ全件を渡す）。
    ///
    /// 反復するのは**項目に紐づくマクロ**（`$F` / `$N` / `$MF`）を使っている登録だけである。
    /// どのマクロも項目を指していない登録を N 回起動しても、どの起動もその項目と無関係で、
    /// 同じプロセスが N 個並ぶだけになる。判定は
    /// [`CommandMacro::is_per_item`](crate::domain::user_command::CommandMacro::is_per_item)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_item: Option<bool>,
    /// 外部プログラムの代わりに、内蔵コマンドの名前を並べて順に実行する（#1536）。
    /// `["select-all", "clipboard-copy"]` のように書く。
    ///
    /// [`program`](Self::program) とは**どちらか一方**だけを書く。両方を書いた登録は
    /// 実行できない（[`is_runnable`](Self::is_runnable)）——どちらを動かすつもりかを
    /// こちらで推測すると、利用者が見ている名前と違うものが動く。
    ///
    /// 名前の照合（内蔵コマンドに実在するか）はここでは見ない。語空間を持つのは
    /// [`command_registry`](crate::presentation::command_registry) である（`alias` と同じ）。
    /// 書けるのは内蔵コマンドだけで、ユーザーコマンドのエイリアスは書けない——自分自身を
    /// 名指す列で再帰しないため。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<String>>,
}

impl UserCommandConfig {
    /// 前後の空白を落とした表示名。空欄なら `None`。
    pub fn display_name(&self) -> Option<&str> {
        Self::non_empty(self.name.as_deref())
    }

    /// 前後の空白を落としたエイリアス（#1344）。空欄なら `None`。
    ///
    /// **語形が正しいかも内蔵と衝突しないかもここでは見ない**（`command_registry` の役目）。
    pub fn alias(&self) -> Option<&str> {
        Self::non_empty(self.alias.as_deref())
    }

    /// 前後の空白を落とした実行ファイル。空欄なら `None`。
    pub fn program(&self) -> Option<&str> {
        Self::non_empty(self.program.as_deref())
    }

    /// 引数テンプレート。未設定・空欄は `""`（引数なし）。**間の空白は区切りなので残す**。
    pub fn args(&self) -> &str {
        self.args.as_deref().map(str::trim).unwrap_or_default()
    }

    /// 作業ディレクトリのテンプレート。未設定・空欄なら `None`。
    pub fn working_dir(&self) -> Option<&str> {
        Self::non_empty(self.working_dir.as_deref())
    }

    /// 掲載する対象を絞るファイル名パターン（#1358）。未設定・空欄なら `None`＝常に掲載。
    ///
    /// **読めるかどうか（`NameMatcher` に通るか）はここでは見ない。** `is_runnable` に混ぜると、
    /// パターンを打ち間違えただけで登録そのものがランチャーから消え、直す手掛かりが無くなる。
    pub fn patterns(&self) -> Option<&str> {
        Self::non_empty(self.patterns.as_deref())
    }

    /// 掲載する対象を絞る項目条件（#1736）。未設定・空欄なら `None`＝常に掲載。
    ///
    /// **読めるかどうか（`ItemCondition::parse` が空になるか）はここでは見ない。** `patterns`
    /// と同じ理由で、打ち間違えただけで登録そのものが消える事故を避ける。
    pub fn when(&self) -> Option<&str> {
        Self::non_empty(self.when.as_deref())
    }

    /// チェック項目 1 件ごとに起動するか（#1345）。未設定は偽（＝#1345 以前の挙動）。
    ///
    /// **ここが真でも必ず反復するとは限らない。** 実際に割るかどうかは引数テンプレートが
    /// 項目に紐づくマクロを使っているかで決まる（起動の判定側が見る）。ここが持つのは
    /// 利用者が書いた値そのものである。
    pub fn per_item(&self) -> bool {
        self.per_item.unwrap_or(false)
    }

    /// 順に実行する内蔵コマンドの名前（#1536）。前後の空白を落とし、空欄の要素は落とす。
    /// 1 つも残らなければ空（＝列を持たない登録）。
    pub fn steps(&self) -> Vec<&str> {
        self.steps
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|step| step.trim())
            .filter(|step| !step.is_empty())
            .collect()
    }

    /// ランチャーに出せる登録か。表示名があり、実行ファイルと内蔵コマンドの列（#1536）の
    /// **ちょうど一方**を持つ。
    ///
    /// 両方を持つ登録を落とすのは、どちらを動かすかをこちらで決めると利用者が名前から
    /// 期待したのと違うものが動くため。設定ダイアログはこの組み合わせを保存させない。
    pub fn is_runnable(&self) -> bool {
        self.display_name().is_some() && (self.program().is_some() != !self.steps().is_empty())
    }

    /// この登録を出す右クリックメニュー（#1440）。未設定なら空＝どこにも出さない。
    pub fn context_menus(&self) -> Vec<crate::domain::user_command::ContextMenuScope> {
        crate::domain::user_command::parse_context_menus(
            self.context_menus.as_deref().unwrap_or_default(),
        )
    }

    /// この登録を `scope` の右クリックメニューへ出すか（#1440）。
    pub fn shows_in(&self, scope: crate::domain::user_command::ContextMenuScope) -> bool {
        self.context_menus().contains(&scope)
    }

    fn non_empty(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|v| !v.is_empty())
    }
}

/// 自然順ソート（#1357）の既定値。Explorer が `StrCmpLogicalW` による自然順を既定に
/// しているのに合わせて **ON**。
///
/// 設定が無いときの既定はここ 1 か所だけが持つ。実行時の現在値を保持する
/// `application::name_sort` の静的フラグの初期値もこの定数から取る（起動直後、設定を
/// 読み込む前に走るコードが別の既定で動かないようにするため）。
pub const DEFAULT_NATURAL_SORT: bool = true;

/// 並べ替えの共通設定（#1357）。`[sort]` セクション。
///
/// フォルダー個別の [`ViewProperties`] ではなくアプリ全体の設定にしているのは、名前の比較規則が
/// 一覧・ツリー・列挙ワーカーの整列で共通の前提になっているため（フォルダーごとに変えると
/// 「どの規則で整列済みか」が経路ごとに割れる）。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct SortConfig {
    /// ファイル名中の連番を数値として比較するか（自然順）。`None`/未設定は**有効**
    /// （Explorer が `StrCmpLogicalW` による自然順を既定にしているのに合わせたオプトアウト設定）。
    #[serde(default)]
    pub natural: Option<bool>,
}

/// 常時オートフィット（#1829）の既定値。現行の見え方（保存済みの列幅で開く）を変えない
/// **オフ**＝オプトイン。
///
/// 設定が無いときの既定はここ 1 か所だけが持つ。実行時の現在値を保持する
/// [`item_list_view::autofit`] の静的フラグの初期値もこの定数から取る（起動直後、設定を
/// 読み込む前に走るコードが別の既定で動かないようにするため。[`DEFAULT_NATURAL_SORT`] と同じ）。
///
/// [`item_list_view::autofit`]: crate::presentation::itemviews::item_list_view
pub const DEFAULT_AUTO_FIT_COLUMNS: bool = false;

/// 幅が足りないときの列の自動非表示（#1422）の既定値。詳細表示に横スクロールが無く、狭い
/// ペインでは右側の列が切れて見えないので、**オン**（優先度の低い列から自動で隠す）。
///
/// 設定が無いときの既定はここ 1 か所だけが持つ。実行時の現在値を保持する
/// [`item_list_view::auto_hide`] の静的フラグの初期値もこの定数から取る
/// （[`DEFAULT_AUTO_FIT_COLUMNS`] と同じ）。
///
/// [`item_list_view::auto_hide`]: crate::presentation::itemviews::item_list_view
pub const DEFAULT_AUTO_HIDE_COLUMNS: bool = true;

/// 詳細表示の列の共通設定（#1829）。`[columns]` セクション。
///
/// フォルダー個別の [`ViewProperties`] ではなくアプリ全体の設定にしているのは、この機能の
/// 価値が「**開いた先で毎回合っている**」ことだから。フォルダーごとに入れて回るなら明示操作の
/// オートフィット（#1499・列境界のダブルクリック / ヘッダー右クリック）で足りてしまい、
/// 設定として分けた意味が消える（[`SortConfig`] がアプリ全体である理由と同じ形の判断）。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct ColumnsConfig {
    /// 表示中の全列を常に内容へ合わせ続けるか。`None`/未設定は**無効**
    /// （[`DEFAULT_AUTO_FIT_COLUMNS`]）。読み出しは
    /// [`AppConfig::auto_fit_columns_enabled`] を通す。
    #[serde(default)]
    pub auto_fit: Option<bool>,
    /// 幅が足りないとき優先度の低い列から自動で隠すか。`None`/未設定は**有効**
    /// （[`DEFAULT_AUTO_HIDE_COLUMNS`]）。手動の可視集合 `visible_columns` は書き換えない（#1422）。
    /// 読み出しは [`AppConfig::auto_hide_columns_enabled`] を通す。
    #[serde(default)]
    pub auto_hide: Option<bool>,
}

/// 即時フィルター（#642）の共通設定（#1442）。`[filter]` セクション。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct FilterConfig {
    /// 即時フィルターが掛かっているときの「上へ」を、まずフィルター解除に充てるか
    /// （Tablacus Explorer の `clearfilterwithup` 相当）。`None`/未設定は**無効**
    /// （既定オフ＝従来どおり 1 回で親フォルダーへ移動する）。
    ///
    /// **既定はオフ**。「上へ」を押した回数と移動した階層が 1 対 1 でなくなる方向の変更なので、
    /// 現行の操作感を変えずに済むオプトインにしてある。
    #[serde(default)]
    pub clear_on_go_up: Option<bool>,

    /// 全フォルダー共通の常時非表示パターン（#1457）。1 要素 1 パターン、`*`/`?` のワイルドカードで
    /// **名前全体**に一致した項目（ファイル・フォルダーとも）を一覧とツリーから除外する。
    /// 大小文字は無視する。`None`/空は無効（既定オフ＝DOpus の global filters と同じ既定）。
    #[serde(default)]
    pub hide_patterns: Option<Vec<String>>,

    /// 保持フィルター（#1347）の照合語を、フォルダーを選んだコピー/移動とフォルダーサイズの
    /// 配下計算にも効かせるか（#2229）。`None`/未設定は**無効**。
    ///
    /// **既定はオフ**。on にすると、保持フィルターが張られたまま行うコピー/移動は
    /// フォルダーの配下から照合語に一致しないファイルを黙って除外する——気付かないうちに
    /// 一部だけが運ばれると、利用者はそれをデータ欠落と誤認しうるため、オプトインにしてある。
    #[serde(default)]
    pub held_scopes_operations: Option<bool>,
}

/// マウス・カーソルによる移動の既定動作（#1506）。`[navigation]` セクション。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct NavigationConfig {
    /// 一覧の余白（行のない領域）のダブルクリックで親フォルダーへ移動するか
    /// （xplorer² / Files の定番操作）。`None`/未設定は**無効**（既定オフ＝従来どおり
    /// 余白のダブルクリックでは何も起きない）。
    ///
    /// **既定はオフ**。余白は選択解除のために押す場所でもあり、素早く 2 回押しただけで
    /// 場所が変わるのは現行の操作感を変える方向なので、オプトインにしてある。
    #[serde(default)]
    pub blank_double_click_go_up: Option<bool>,

    /// 一覧の端で ↑↓ を押したとき反対の端へ回り込むか（#1482）。`None`/未設定は**無効**
    /// （既定オフ＝従来どおり端で止まる）。
    #[serde(default)]
    pub wrap_cursor: Option<bool>,

    /// グループ非表示の一覧で、左ペインの ← / 右ペインの → を親フォルダーへの移動に使うか
    /// （#1482）。`None`/未設定は**無効**（既定オフ＝従来どおり何も起きない）。
    #[serde(default)]
    pub side_arrow_go_up: Option<bool>,

    /// 親が無い場所（ルート）で Backspace を押したとき `drives://` へ移動するか（#1482）。
    /// `None`/未設定は**無効**（既定オフ＝従来どおり移動せず、その場所を読み直すだけ）。
    #[serde(default)]
    pub root_backspace_drives: Option<bool>,

    /// 項目上でのダブルクリック時、押されている修飾キー（`"Ctrl"` / `"Alt+Shift"` 等の表記）に
    /// 応じて実行するコマンド名を割り当てる（#1737）。`None`/未設定は**空**（既定は従来どおり
    /// 開く/移動のみで、修飾キー別の割当は無い）。コマンド名の語彙は `[keybindings]` /
    /// `[mouse_gestures]` と共通（#1344 のユーザーコマンドのエイリアスも同じ枠で解決する）。
    #[serde(default)]
    pub double_click: Option<BTreeMap<String, String>>,
    /// ドライブごとの最終訪問ディレクトリ（#1350）を記憶し、ドライブバーから入場するときに
    /// そこへ戻すか。`None`/未設定は**有効**（既定オン）。
    #[serde(default)]
    pub remember_drive_dirs: Option<bool>,
    /// フォルダーごとの最後のカーソル位置（#1405）を記憶し、再訪問時に復元するか。
    /// `None`/未設定は**有効**（既定オン）。オフでも記録自体は続け、復元だけ止める
    /// （`remember_drive_dirs` と同じ流儀）。
    #[serde(default)]
    pub remember_cursor_positions: Option<bool>,
}

/// `[keybindings]` の 1 エントリ（#1351）。平らな `"chord" = "コマンド名"` か、
/// 文脈別のサブテーブル（`[keybindings.list]` / `[keybindings.tree]`）のどちらか。
///
/// `untagged` なので、文字列なら [`Command`](Self::Command)、テーブルなら
/// [`Section`](Self::Section) になる。`toml::Value::try_into` 経路でも取りこぼさない。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum KeybindingEntry {
    /// 平らな値（コマンド名。空文字列は無効化）。
    Command(String),
    /// 文脈別の節（chord → コマンド名）。節名の解釈は presentation 層の `merge` が持つ。
    Section(BTreeMap<String, String>),
}

/// コマンドバーの構成（#2604）。`[command_bar]` セクション。
///
/// 各要素はコマンド名（`command_registry` の `name` / エイリアス、`[[user_commands]]` の alias も可）か
/// `"separator"`（区切り線）。**書かれた文字列のまま保持し、正規化した結果を書き戻さない**——
/// 不明名を捨てた並びを保存すると、利用者が書いた設定が保存で消えるため。
/// 片方の列が無ければ、その列は既定構成になる（空配列 `[]` は「空」）。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandBarConfig {
    /// 帯へ直接置くボタンの並び。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<Vec<String>>,
    /// 「…」オーバーフローメニューへ収める並び。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow: Option<Vec<String>>,
}

/// マウスジェスチャ（#1436）。`[mouse_gestures]` セクション。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct MouseGestureConfig {
    /// マウスジェスチャを有効にするか。`None`/未設定は**有効**。
    #[serde(default)]
    pub enabled: Option<bool>,
    /// 行の上で右ボタンを押したときの既定動作（`"drag"` / `"gesture"`）。`None`/未設定・未知の
    /// 値は `"drag"`（従来どおり右ドラッグ）扱い。
    #[serde(default)]
    pub on_items: Option<String>,
    /// ジェスチャ表記（`"L"` / `"UD"` 等）→ コマンド名のマップ。既定の割当
    /// （[`crate::domain::mouse_gesture::DEFAULT_GESTURE_BINDINGS`]）に重ねる。値が空文字列の
    /// エントリはその方向列の割当を除去する。
    #[serde(default)]
    pub bindings: Option<BTreeMap<String, String>>,
}

/// 一覧の項目上で右ボタンを押したときの既定動作（[`AppConfig::gesture_on_items`]）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GestureOnItems {
    /// 従来どおり右ドラッグ（コピー/移動）を優先する。
    Drag,
    /// ジェスチャを優先する。
    Gesture,
}

/// [`PreviewConfig::slideshow_interval_secs`] の既定値（秒）。
pub const DEFAULT_SLIDESHOW_INTERVAL_SECS: i64 = 5;
/// [`PreviewConfig::slideshow_interval_secs`] の下限（秒）。
pub const MIN_SLIDESHOW_INTERVAL_SECS: i64 = 1;
/// [`PreviewConfig::slideshow_interval_secs`] の上限（秒）。
pub const MAX_SLIDESHOW_INTERVAL_SECS: i64 = 3600;

/// プレビューのファイル送り（#1408）とスライドショー（#2015）。`[preview]` セクション。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct PreviewConfig {
    /// フォルダーの端まで送ったとき、隣のフォルダーへ続けて閲覧するか。
    /// `None`/未設定は**無効**（既定オフ＝端で止まる）。
    ///
    /// **既定はオフ**。送りがペインの現在フォルダーを変える（履歴も積む）方向の変更なので、
    /// 現行の操作感を変えずに済むオプトインにしてある。
    #[serde(default)]
    pub advance_across_folders: Option<bool>,
    /// スライドショーの自動送りの間隔（秒）。`None`/未設定は既定 5 秒。
    /// [`MIN_SLIDESHOW_INTERVAL_SECS`]〜[`MAX_SLIDESHOW_INTERVAL_SECS`] へクランプする。
    ///
    /// 型が `u32` ではなく `i64` なのは [`PaneConfig::inactive_opacity`] と同じ理由——
    /// 範囲外の値を狭い型にすると、その 1 行で `AppConfig` 全体のデシリアライズが失敗し、
    /// 設定がまるごと既定へ戻ってしまう。
    #[serde(default)]
    pub slideshow_interval_secs: Option<i64>,
    /// 選んでも自動では読み込まないファイルのパターン（#1471）。区切りかドライブの `:` を
    /// 含む要素は場所（`\\*` / `L:\*` / `C:\big`、そのフォルダー自身と配下）、含まない要素は
    /// 名前（`*.pdf`）。解釈は [`PreviewExclusion`](crate::application::preview_exclusion::PreviewExclusion)。
    /// `None`/未設定は何も除外しない（現行挙動）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excludes: Option<Vec<String>>,
}

/// 操作確認ポリシー（#1484）。`[confirmations]` セクション。
///
/// 「操作前に確認を出すか」を種別ごとに持ち、あわせて「マークが無いまま操作を起こしたときに
/// 何をするか」を持つ。**どちらも「どこで手を止めるか」の設定**で、#1448 の無人モード
/// （確認を減らす方向）と同じ設定パネルにまとめてある——増やす設定と減らす設定が別々の
/// 場所にあると、利用者はどちらか一方しか見つけられない。
///
/// `[file_operations]`（#1583 / #1486 / #1448）と分けてあるのは、あちらが「運ぶときに何を
/// 保つか」の設定だから。同じ転送の話でも読む場面が違う。
///
/// **`None`（未設定）はすべて現行挙動**。既定値そのものは
/// [`ConfirmableOp::default_enabled`](crate::domain::confirm_policy::ConfirmableOp::default_enabled)
/// と [`UnmarkedAction::from_config_str`](crate::domain::confirm_policy::UnmarkedAction::from_config_str)
/// が単独で持ち、ここには書かない——設定パネルの初期値と config の既定が同じ 1 か所から
/// 決まらないと、既定を変えたときに片方だけ残る。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfirmationsConfig {
    /// コピーを始める前に確認するか。`None`/未設定は**無効**（既定オフ＝現行挙動）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_copy: Option<bool>,
    /// 移動を始める前に確認するか。`None`/未設定は**無効**（既定オフ＝現行挙動）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_move: Option<bool>,
    /// ごみ箱へ送る削除の前に確認するか。`None`/未設定は**有効**（既定オン＝現行挙動）。
    ///
    /// **ここだけ既定が逆向き**なのは、削除の確認がもともと常に出ているから。オフにすると
    /// 確認が消えるので、これは「確認を減らす」側のトグルになる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_delete: Option<bool>,
    /// 恒久削除（#862）の前に確認するか。`None`/未設定は**有効**（既定オン＝現行挙動）。
    ///
    /// 通常削除と分けてあるのは、Files の「常時 / 完全削除のみ / 確認なし」の 3 通りを
    /// 2 つのトグルの組み合わせで表せるようにするため。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_permanent_delete: Option<bool>,
    /// マークが 1 件も無いまま操作を起こしたときの既定動作。
    /// `"operate"`（既定・現行挙動＝カーソル行を対象にする）/ `"mark"` / `"nothing"`。
    ///
    /// 綴りの解釈は
    /// [`UnmarkedAction::from_config_str`](crate::domain::confirm_policy::UnmarkedAction::from_config_str)
    /// が 1 か所で持ち、未知の綴りも現行挙動へ落ちる——誤記が「操作キーが効かない」に
    /// 化けない側へ倒す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmarked_action: Option<String>,
    /// コピー / 移動の宛先を、転送を始める前にダイアログで確認するか（#1403）。
    /// `None`/未設定は**無効**（既定オフ＝現行挙動＝2 ペインなら反対ペインへ即投入）。
    ///
    /// 有効にすると 2 ペインでも宛先入力ダイアログが出て、初期値は反対ペインの現在フォルダー。
    /// そのまま Enter なら現行と同じ結果で、書き換えれば任意の場所へ運べる。1 ペインは元から
    /// 尋ねているので変わらない。効くのは `C` / `M`（と階層保持・畳みの変種）だけで、
    /// ドラッグ＆ドロップ・貼り付け・登録フォルダーへの転送には効かない——それらは宛先が
    /// 操作そのもので決まっている。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_transfer_destination: Option<bool>,
}

/// コピー / 移動の振る舞い（#1583 / #1486）。`[file_operations]` セクション。
///
/// アクセス権（ACL）の扱いと、フォルダーの更新日時を保持するかどうか。
///
/// 値の解釈（既定値・未知の綴りの倒し方）は [`crate::domain::acl`] が単独で持つ。ここは生の
/// 文字列を運ぶだけで、`None` はどちらも「既定＝Windows の既定のまま（現行挙動）」を意味する。
///
/// **既定を現行挙動にしてあるのは、どちらの選択にも事故の方向があるから**。継承し直せば元の
/// 明示 ACE は落ち、持ち込めば緩すぎる ACE が制限の厳しい場所へ付いてくる。利用者が選んだ
/// ときだけ書き換える。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct FileOperationsConfig {
    /// コピー / 複製先のアクセス権。`"inherit"`（既定・現行挙動）/ `"preserve"`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_acl: Option<String>,
    /// 移動先のアクセス権。`"keep"`（既定・現行挙動）/ `"reinherit"`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_acl: Option<String>,
    /// コピー / 移動で作られたフォルダーの**更新日時**を出所のものへ揃えるか（#1486）。
    /// `None`/未設定は無効（既定・現行挙動）。
    ///
    /// **既定を現行挙動にしてある**のは ACL と同じ理由。既存の宛先フォルダーへマージする
    /// コピーでは、宛先フォルダー自身の更新日時も出所の値で上書きされる——利用者が選んだ
    /// ときだけ書き換える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserve_dir_timestamps: Option<bool>,
    /// 集中複写 / 集中移動（#1479）で、所在を名前へ畳むときの**区切り文字**。
    /// `None`/未設定は既定の
    /// [`DEFAULT_FLATTEN_SEPARATOR`](crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR)。
    ///
    /// `2024\Q1` に在る `a.txt` は `2024_Q1_a.txt` として置かれる。**1 文字で、ファイル名に
    /// 使える綴りでなければならない**——`/` `\` `:` を置くと畳んだ名前が別の場所を指す。
    /// 解釈は [`AppConfig::flatten_separator`] が 1 か所で持ち、反する綴りは既定へ落ちる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatten_separator: Option<String>,
    /// 無人モードの既定動作（#1448）。`"off"`（既定・現行挙動＝衝突のたびに確認する）/
    /// `"overwrite"` / `"skip"` / `"keep-both"` / `"newer"`。
    ///
    /// **既定が現行挙動**なのは ACL・フォルダー日時と同じで、理由はより強い——ここで
    /// 「上書き」へ倒れると、設定を触っていない利用者のコピーが黙って既存を壊す。綴りの
    /// 解釈は [`UnattendedPolicy::from_config_str`](crate::domain::job_ui::UnattendedPolicy::from_config_str)
    /// が 1 か所で持ち、未知の綴りも確認する側へ落ちる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<String>,
    /// 更新日時の比較で「同時刻」とみなす許容差（秒。#1485）。`None`/未設定は既定
    /// [`DEFAULT_TOLERANCE_SECS`](crate::domain::timestamp_tolerance::DEFAULT_TOLERANCE_SECS)、
    /// `0` は厳密比較。読み出し時に上限へクランプする。
    ///
    /// **ここだけ既定が「現行挙動」ではない。** 比較マーク（#861）とフォルダー同期（#940）は
    /// 以前から同じ 2 秒をハードコードしていたので既定のままなら変わらないが、上書き確認
    /// ダイアログの「新しい」印は厳密比較だったため、既定でも印の出方が変わる——それが
    /// #1485 の狙い（FAT / クラウド往復のファイルが恒久的に「新しい」と出続けるのを止める）。
    /// 表示が変わるだけで、何が上書きされるかは変わらない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_tolerance_secs: Option<u32>,
    /// 無関係な宛先どうしのコピー / 移動 / 複製 / 圧縮 / 展開を並列に走らせるか（#1475）。
    /// `None`/未設定は無効（既定・現行挙動＝1 件ずつ直列）。
    ///
    /// **既定を現行挙動にしてある**のは、HDD ではヘッドシーク競合で並列のほうが遅くなり、
    /// それを機械で判別できないから。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_transfers: Option<bool>,
    /// コピー後に出所と宛先を読み直して SHA-256 で照合するか（#1387）。コピーにだけ効き、
    /// 移動は `verify_after_move`。`None`/未設定は無効（既定・現行挙動＝照合しない）。
    ///
    /// **既定を現行挙動にしてある**のは、照合が読み直しの分だけ転送時間を増やすから。宛先入力
    /// ダイアログでは、この値が確認ダイアログの初期値になり、その 1 回だけ上書きできる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_after_copy: Option<bool>,
    /// FS をまたぐ移動・別ボリュームの移動で、出所を消す前に出所と宛先を読み直して SHA-256 で
    /// 照合するか（#2621）。同じボリューム内の移動は中身を書き直さないので照合しない。`None`/
    /// 未設定は無効（既定・現行挙動＝照合しない）。
    ///
    /// **既定を現行挙動にしてある**理由と、宛先入力ダイアログの初期値になる点は
    /// `verify_after_copy` と同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_after_move: Option<bool>,
    /// ジョブ完了・入力待ちのとき、窓が前面に無ければタスクバーのボタンを点滅するか（#2669）。
    /// `None`/未設定は無効（既定・現行挙動＝点滅しない）。
    ///
    /// **既定を現行挙動にしてある**のは、別の作業をしている利用者の注意を勝手に引かないため。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_flash_taskbar: Option<bool>,
    /// ジョブ完了・入力待ちのとき、窓が最小化されていたら元のサイズへ戻すか（#2669）。
    /// `None`/未設定は無効（既定・現行挙動＝最小化のまま）。
    ///
    /// **既定を現行挙動にしてある**理由は `attention_flash_taskbar` と同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_restore_minimized: Option<bool>,
    /// 仮想ごみ箱（#1434）の保持日数。`None`/未設定は既定 7 日、`0` は無効（ごみ箱の無い保存先は
    /// 従来どおり恒久削除）。読み出し時に上限 3650 日へクランプする。
    ///
    /// 解釈は [`AppConfig::virtual_trash_days`] が 1 か所で持つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_trash_days: Option<u32>,
    /// 仮想ごみ箱（#1434）へ退避する 1 回の削除の合計サイズの上限（MiB）。`None`/未設定は既定
    /// 1024 MiB。超えたら**何も消さずに**エラーにする。読み出し時に 1〜1048576 へクランプする。
    ///
    /// 解釈は [`AppConfig::virtual_trash_max_bytes`] が 1 か所で持つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_trash_max_mb: Option<u64>,
    /// 永続操作ログ（#1449）の保持件数。`None`/未設定は既定 1000、`0` は記録しない。読み出し時に
    /// 上限 100000 へクランプする。
    ///
    /// 解釈は [`AppConfig::operation_log_max_entries`] が 1 か所で持つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_log_max_entries: Option<u32>,
    /// スマートペースト（#1367）で、クリップボードのテキスト/画像から作るファイル名の
    /// **strftime 書式**（拡張子は含めない）。`None`/未設定は既定 `"clip_%Y%m%d_%H%M%S"`
    /// （application 層の `smart_paste::DEFAULT_PASTE_NAME_FORMAT`）。
    ///
    /// 書式が不正・ファイル名に使えない結果になる場合の既定への倒しは `smart_paste` が持つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste_name_format: Option<String>,
    /// クリップボード履歴（#1433）に残す世代数。`None`/未設定は既定 15、`0` は記録しない。
    /// 読み出し時に上限 100 へクランプする。
    ///
    /// 解釈は [`AppConfig::clipboard_history_size`] が 1 か所で持つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_history_size: Option<u32>,
}

/// クリップボード履歴（#1433）の保持世代数の既定。
pub const DEFAULT_CLIPBOARD_HISTORY_SIZE: usize = 15;
/// クリップボード履歴の保持世代数の上限。
pub const MAX_CLIPBOARD_HISTORY_SIZE: usize = 100;

/// 仮想ごみ箱（#1434）の保持日数の既定。
pub const DEFAULT_VIRTUAL_TRASH_DAYS: u32 = 7;
/// 仮想ごみ箱の保持日数の上限（約 10 年）。
pub const MAX_VIRTUAL_TRASH_DAYS: u32 = 3650;
/// 仮想ごみ箱の退避サイズ上限（MiB）の既定。
pub const DEFAULT_VIRTUAL_TRASH_MAX_MB: u64 = 1024;
/// 仮想ごみ箱の退避サイズ上限（MiB）の最大（1 TiB）。
pub const MAX_VIRTUAL_TRASH_MAX_MB: u64 = 1_048_576;
/// 永続操作ログ（#1449）の保持件数の既定。
pub const DEFAULT_OPERATION_LOG_MAX_ENTRIES: u32 = 1000;
/// 永続操作ログの保持件数の上限。
pub const MAX_OPERATION_LOG_MAX_ENTRIES: u32 = 100_000;

/// ディレクトリ監視（自動更新）のチューニング（#1375）。`[watch]` セクション。
///
/// **チューニング**の値の解釈（既定値・クランプ・除外パターンの読み方）は
/// [`WatchTuning`](crate::application::watch_tuning::WatchTuning) が単独で持つ。ここは生の値を
/// 運ぶだけで、`None` はすべて「既定＝現行挙動」を意味する。
///
/// [`on_folder_gone`](WatchConfig::on_folder_gone) だけはチューニングではなく**動作の選択**なので
/// `WatchTuning` に載せない（載せると「この設定はチューニングを変える」＝監視の張り直しが要る、
/// という `WatchState::apply_config` の意味が崩れる）。解釈は
/// [`AppConfig::closes_tab_when_folder_gone`] が単独で持つ。
///
/// 自動更新の**一時停止**はここに無い。セッション限りの状態として持ち、保存しない——
/// 保存すると、止めたまま再起動した利用者に一覧が黙って古いまま出続ける。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchConfig {
    /// 変更検知後に追加の変更をまとめるデバウンス窓（ミリ秒）。`None`/未設定は既定 150ms
    /// （現行挙動）。読み出し時に 10〜10000ms へクランプする。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_ms: Option<u32>,
    /// 表示中フォルダーの項目数がこの数**以上**なら自動更新しない。`None`/未設定と `0` は
    /// 無制限（現行挙動）。項目数が分かるのは一覧だけなので、ツリーのノード監視には効かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
    /// 監視しないパスのワイルドカードパターン（`*` / `?` / `[...]`）。パターンが指す
    /// フォルダー自身と配下すべてが対象外になる。不安定な SMB サーバー等を丸ごと外す用途。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excludes: Option<Vec<String>>,
    /// 表示中のフォルダーが**確かに消えた**と分かったときの動作（#1991）。
    /// `"ancestor"`（最寄りの既存の祖先へ移動・既定＝現行挙動）か `"close-tab"`（そのタブを
    /// 閉じる）。読み取りは [`AppConfig::closes_tab_when_folder_gone`] を使う。
    ///
    /// `new_tab_location` と同じく enum ではなく文字列で持つ（未知の値で config 全体が既定へ
    /// 落ちるのを避けるため）。真偽値にしないのは、これが「機能の on/off」ではなく**2 つの動作の
    /// 二択**だからで、第 3 の落とし先を後から足す余地も残る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_folder_gone: Option<String>,
}

/// [`WatchConfig::on_folder_gone`] の値: 最寄りの既存の祖先へ移動する（既定・現行挙動、#552）。
pub const WATCH_ON_FOLDER_GONE_ANCESTOR: &str = "ancestor";
/// [`WatchConfig::on_folder_gone`] の値: そのフォルダーを表示していたタブを閉じる（#1991）。
pub const WATCH_ON_FOLDER_GONE_CLOSE_TAB: &str = "close-tab";

/// アイコン取得の応答性チューニング（#1374）。`[icons]` セクション。
///
/// 値の解釈（モード文字列・拡張子の正規化・タイムアウトのクランプ）は
/// [`IconTuning`](crate::application::icon_tuning::IconTuning) が単独で持つ。ここは生の値を
/// 運ぶだけで、`None` はすべて「既定＝現行挙動」を意味する。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct IconConfig {
    /// アイコン取得モード。`"normal"`（既定・現行挙動）/ `"network-simple"`（ネットワーク
    /// パスだけ簡易）/ `"simple"`（常に簡易）。未知の文字列は既定へ倒す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// 常に簡易アイコンで済ませる拡張子（`"exe"` / `".exe"` のどちらでも書ける）。
    /// シェル拡張やウイルス対策ソフトが噛んで遅くなる種別を名指しで外す用途。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simple_extensions: Option<Vec<String>>,
    /// アイコン 1 件の取得がこの時間（ミリ秒）を超えたら、以後そのボリュームを簡易へ落とす。
    /// `None`/未設定と `0` は無効（現行挙動）。読み出し時に 50〜60000ms へクランプする。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
}

/// ネットワーク共有の到達性プローブの設定（#1376）。`[network]` セクション。
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkConfig {
    /// 列挙の前に TCP 445 へ接続を試みる予算（ミリ秒）。`None`/未設定は
    /// [`NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS`]、`0` はプローブ無効（従来どおり OS に任せる）。
    /// それ以外は読み出し時に 100〜10000ms へ丸める。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachability_timeout_ms: Option<u32>,
}

/// [`NetworkConfig::reachability_timeout_ms`] の既定値（ミリ秒）。
///
/// **2 秒を割らない。** Windows は接続の拒否（RST）を受けても SYN を再送し、拒否が返るまで
/// 約 2.05 秒かかる（#1376 で実測）。予算がこれより短いと、生きていて 445 を閉じている
/// ホストを「応答なし」と区別できず、到達不能と誤って列挙を止める。
pub const NETWORK_REACHABILITY_TIMEOUT_DEFAULT_MS: u32 = 2500;
/// [`NetworkConfig::reachability_timeout_ms`] の下限（`0` を除く）。
pub const NETWORK_REACHABILITY_TIMEOUT_MIN_MS: u32 = 100;
/// [`NetworkConfig::reachability_timeout_ms`] の上限。
pub const NETWORK_REACHABILITY_TIMEOUT_MAX_MS: u32 = 10_000;

/// タスクバーのジャンプリスト設定（#799）。`[jump_list]` セクション。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct JumpListConfig {
    /// 「最近」カテゴリを載せるか。`None`/未設定は**有効**（既定オン）。`false` にすると
    /// 訪問履歴をジャンプリストへ出さない（「ピン留め」は残る）。
    #[serde(default)]
    pub recent_enabled: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct SharePointConfig {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
    /// 左ペインのツリールートへ表示するか。`None`/未設定は無効（false）扱い（既定オフ）。
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct OneDriveConfig {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
    /// 左ペインのツリールートへ表示するか。`None`/未設定は無効（false）扱い（既定オフ）。
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// Google Drive の OAuth クライアント情報（Bring-your-own credentials）。
///
/// Google の「デスクトップアプリ」型 OAuth は PKCE を用いても token 交換に
/// `client_secret` が必須なため secret をドロップできない。NextFiler は公式 secret を
/// 同梱せず、ユーザーが自分の GCP プロジェクトで発行した `client_id` / `client_secret` を
/// 登録する方式を採る。
///
/// `client_id` は公開識別子のため config.toml に平文で保存するが、`client_secret` は
/// DPAPI で暗号化して別ファイルに保存し、**config.toml には書き出さない**
/// (`skip_serializing`)。旧 config.toml に平文の `client_secret` が残っている場合は
/// 読み取り時のみ受け取り、起動時に DPAPI ストアへ移行する。
///
/// `export_*` は認証とは無関係で、**ネイティブ形式を持ち出すときの形式**（#1885）。
/// `[google_drive]` セクションは Google Drive に関する設定の置き場なので、認証情報と
/// 同じ表に載せる（セクションを 2 つに割ると、設定ダイアログの 1 ページが 2 つの表を
/// clone-modify-write することになる）。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct GoogleDriveConfig {
    pub client_id: Option<String>,
    /// 旧 config.toml 互換の読み取り専用フィールド（移行用）。
    /// DPAPI 保護のため toml へは書き出さない。
    #[serde(skip_serializing, default)]
    pub client_secret: Option<String>,
    /// 左ペインのツリールートへ表示するか。`None`/未設定は無効（false）扱い（既定オフ）。
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Google ドキュメントを書き出す形式（#1885）。`None`/未知の綴りは既定（`docx`）。
    #[serde(default)]
    pub export_document: Option<String>,
    /// Google スプレッドシートを書き出す形式（#1885）。`None`/未知の綴りは既定（`xlsx`）。
    #[serde(default)]
    pub export_spreadsheet: Option<String>,
    /// Google スライドを書き出す形式（#1885）。`None`/未知の綴りは既定（`pptx`）。
    #[serde(default)]
    pub export_presentation: Option<String>,
    /// Google 図形描画を書き出す形式（#1885）。`None`/未知の綴りは既定（`png`）。
    #[serde(default)]
    pub export_drawing: Option<String>,
}

/// Dropbox の OAuth クライアント情報。
///
/// Dropbox はパブリッククライアント（ネイティブ）＋PKCE 構成のため、`client_id`（app key）
/// のみを保持する。app secret はソースへ埋め込むべきでなく、PKCE フローでは不要なため
/// フィールドを持たない（過去に `client_secret` を書いた config.toml は読み込み時に無視される）。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct DropboxConfig {
    pub client_id: Option<String>,
    /// 左ペインのツリールートへ表示するか。`None`/未設定は無効（false）扱い（既定オフ）。
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// pCloud の設定（#2534）。
///
/// pCloud は埋め込みの公開 `client_id` とトークン（implicit）フローで動くため、利用者が登録する
/// 資格情報は無く、保持するのは表示の有効/無効だけ。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct PCloudConfig {
    /// 左ペインのツリールートへ表示するか。`None`/未設定は無効（false）扱い（既定オフ）。
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// Box の OAuth クライアント情報（Bring-your-own credentials）。
///
/// Box の OAuth 2.0 は token 交換に `client_secret` が必須（confidential client）で
/// PKCE 非対応のため secret をドロップできない。NextFiler は公式 secret を同梱せず、
/// ユーザーが自分の Box アプリで発行した `client_id` / `client_secret` を登録する方式を採る。
///
/// `client_id` は公開識別子のため config.toml に平文で保存するが、`client_secret` は
/// DPAPI で暗号化して別ファイルに保存し、**config.toml には書き出さない**
/// (`skip_serializing`)。旧 config.toml に平文の `client_secret` が残っている場合は
/// 読み取り時のみ受け取り、起動時に DPAPI ストアへ移行する。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct BoxConfig {
    pub client_id: Option<String>,
    /// 旧 config.toml 互換の読み取り専用フィールド（移行用）。
    /// DPAPI 保護のため toml へは書き出さない。
    #[serde(skip_serializing, default)]
    pub client_secret: Option<String>,
    /// 左ペインのツリールートへ表示するか。`None`/未設定は無効（false）扱い（既定オフ）。
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// 右ドックのサイドペイン（#796 プレビュー / #1507 詳細）が映しているタブ。
///
/// 表示/非表示（[`WindowConfig::preview_visible`]）とは独立に持ち、閉じても保たれる。
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SidePaneTab {
    /// 内容プレビュー（既定・従来の挙動）。
    #[default]
    Preview,
    /// 詳細（メタデータ）。
    Details,
}

/// フローティングプレビュー（#1443）の窓矩形。スクリーン座標・物理ピクセル。
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewWindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// ウィンドウの位置・サイズ・ペイン構成（`[window]` セクション）。
///
/// `#[serde(default)]` を**コンテナ属性として**付けているのは、欠けたフィールドを
/// [`WindowConfig::default`]（x=100 / width=1024 …）から埋めるため（#1289）。
/// フィールド単位の `#[serde(default)]` はフィールド**型**の `Default` を使うので、
/// `width` が `i32::default()` ＝ **0** になり幅ゼロのウィンドウが復元されてしまう。
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct WindowConfig {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub is_maximized: bool,
    pub is_dual_pane: bool,
    pub show_tree_view: bool,
    /// ツールバー（コマンドバー）の表示状態（#1505）。既定 ON。
    ///
    /// 旧 config（フィールド無し）は**コンテナ属性の** `#[serde(default)]` が
    /// [`WindowConfig::default`] から埋めるので `true`＝従来どおり表示になる。
    /// フィールド単位の `#[serde(default)]` だと `bool::default()` ＝ `false` になり、
    /// 更新しただけでツールバーが消える（#1289 と同じ罠）。
    pub show_toolbar: bool,
    /// 登録フォルダー常設バー（フォルダーバー、#1431）の表示状態。既定 OFF。
    ///
    /// フィールド単位の `#[serde(default)]` は付けない（コンテナ属性が
    /// [`WindowConfig::default`] から埋める。`show_toolbar` と同じ規約）。
    pub show_folder_bar: bool,
    /// ステータスバーの表示状態（#1505）。既定 ON。既定の埋まり方は
    /// [`WindowConfig::show_toolbar`] と同じ。
    pub show_status_bar: bool,
    pub splitter_pos: Option<f32>,
    /// ツリービューの幅（作業幅に対する比率、#1420）。`None` は既定（`LayoutState` の
    /// `tree_splitter_pos` 既定）を使う。ユーザーが splitter で変えた値をここへ保存する。
    ///
    /// 幅そのもの（px）ではなく比率で持つのは `splitter_pos` と同じ理由で、ウィンドウ幅や
    /// モニターが変わっても比率のまま追随するため。読み出し時は `sanitize_splitter_pos` で
    /// ドラッグと同じ範囲へ丸める（手で範囲外を書いてもレイアウトが壊れない）。
    #[serde(default)]
    pub tree_splitter_pos: Option<f32>,
    pub left_pane_path: Option<String>,
    pub right_pane_path: Option<String>,
    pub left_tabs: Option<Vec<String>>,
    pub left_active_tab_index: Option<usize>,
    /// ロックされている左ペインのタブの index（`left_tabs` の並びに対する index、#1395）。
    /// `left_tabs` の要素を `{path, locked}` のような表形式へ変えないのは、旧ビルドがその形を
    /// デシリアライズできず**コンテナ属性の `#[serde(default)]` が発動して config 全体が
    /// 既定へ落ちる**ため（未知フィールドは読み飛ばされるだけの `Vec<usize>` と違う）。
    /// ロックが無ければ書かない（`None`、`Some(vec![])` は使わない）。
    #[serde(default)]
    pub left_locked_tabs: Option<Vec<usize>>,
    pub right_tabs: Option<Vec<String>>,
    pub right_active_tab_index: Option<usize>,
    /// [`left_locked_tabs`](Self::left_locked_tabs) と同じ規約の右ペイン版。
    #[serde(default)]
    pub right_locked_tabs: Option<Vec<usize>>,
    /// プレビュー/詳細情報ペイン（#796）の表示状態。再起動後に復元する。既定 OFF。
    /// 旧 config（フィールド無し）は `serde(default)` で `false` になる。
    #[serde(default)]
    pub preview_visible: bool,
    /// プレビューペインの幅（96 DPI 論理ピクセル）。`None` は既定幅（`LayoutState` の
    /// `preview_width_px` 既定）を使う。ユーザーが splitter で変えた値をここへ保存する。
    #[serde(default)]
    pub preview_width: Option<i32>,
    /// サイドペインが映しているタブ（#1507）。旧 config（フィールド無し）は
    /// コンテナ属性の `#[serde(default)]` が [`SidePaneTab::Preview`] を埋める。
    pub side_pane_tab: SidePaneTab,
    /// サイドペインをフローティングの別窓で表示するか（#1443）。既定 OFF（右ドック）。
    pub preview_floating: bool,
    /// 別窓を常に最前面にするか（#1443）。既定 ON。フィールド単位の `#[serde(default)]` は
    /// 付けない（付けると `bool::default()` ＝ false になり、旧 config で最前面が消える。
    /// `show_toolbar` と同じ罠）。コンテナ属性が [`WindowConfig::default`] から埋める。
    pub preview_window_topmost: bool,
    /// 別窓の位置と大きさ（#1443）。`None` は未保存（既定の配置を使う）。
    pub preview_window_bounds: Option<PreviewWindowBounds>,
    /// ツリーのセクション見出しのうち、**折りたたまれている**ものの疑似ルートパス
    /// （`"drives://"` / `"pinned://"` / `"cloud://"` 等）の一覧（#659）。
    ///
    /// 「折りたたみ側」を持つことで、**ここに無いセクションは既定＝展開**になる。
    /// セクション構成が変わっても（クラウド無効化・セクション追加）欠損キーは自動的に
    /// 展開へフォールバックするため、移行処理が要らない。旧 config（フィールド無し）は
    /// `serde(default)` で `None`＝全展開。
    #[serde(default)]
    pub collapsed_tree_sections: Option<Vec<String>>,
    /// ツリーで**展開中**のフォルダーノードの物理パス文字列（`C:\Users\foo` の形）の一覧
    /// （#1456）。再起動後に開き直す。
    ///
    /// [`collapsed_tree_sections`](Self::collapsed_tree_sections) と逆に「展開側」を持つ。
    /// セクション見出しは向こうが持っているので**ここには載せない**——同じ状態を 2 か所で
    /// 管理すると、片方だけ書き換わったときにどちらが勝つかが暗黙になる。
    ///
    /// 載るのは**ローカルの実パスだけ**。クラウド・接続型 FS・書庫を載せると、アプリを開いた
    /// だけで OAuth のリフレッシュや SFTP の接続が走る（絞るのは収集側の
    /// `TreeController::collect_expanded_nodes`）。
    ///
    /// 並びは**浅い順**。復元は祖先から順に開いて子を読み込む前提に乗っており、順序が崩れると
    /// 上限で切ったときに祖先を失った枝が残る。
    ///
    /// 旧 config（フィールド無し）は `serde(default)` で `None`＝復元なし。
    #[serde(default)]
    pub expanded_tree_nodes: Option<Vec<String>>,
    /// 新規タブを開いたときの初期表示（#1261）。`"current"`（カレントパス・既定）か
    /// `"home"`（ホーム画面 #681）。読み取りは [`AppConfig::new_tab_opens_home`] を使う。
    ///
    /// enum ではなく文字列で持つのは、未知の値が来ても config 全体をデフォルトへ落とさない
    /// ため（`ConfigRepository::load` はデシリアライズ失敗を全体のフォールバックとして扱う）。
    /// 未設定・未知の値はいずれも既定＝カレントパスになる。
    #[serde(default)]
    pub new_tab_location: Option<String>,
    /// 「新しいタブで開く」（#1418）で、同じ場所のタブが既にあるとき合流するか（#1712）。
    /// `"never"`（常に新規タブ・既定）か `"pane"`（そのペインのタブから探して切り替える）。
    /// 読み取りは [`AppConfig::new_tab_finds_existing`] を使う。
    ///
    /// `new_tab_location` と同じく enum ではなく文字列で持つ（未知の値で config 全体が
    /// 既定へ落ちるのを避けるため）。真偽値にしないのは、探す範囲を後から広げる
    /// （全ペイン）余地を値として残しておくため。
    #[serde(default)]
    pub new_tab_find_existing: Option<String>,
    /// 新規タブを**タブ列のどこへ挿すか**（#1994）。`"end"`（末尾・既定＝現行挙動）か
    /// `"adjacent"`（アクティブタブの右隣）。読み取りは [`AppConfig::new_tab_position`] を使う。
    ///
    /// `new_tab_location` と同じく enum ではなく文字列で持つ（未知の値で config 全体が既定へ
    /// 落ちるのを避けるため）。真偽値にしないのは、挿し先を後から増やす（先頭・開いた元の
    /// 右端）余地を値として残しておくため。
    ///
    /// **起動時のタブ復元（#1472）はこの設定を見ない。** 復元は保存された並びをそのまま戻す
    /// のが仕事で、挿入位置の好みを掛けると前回の並びが壊れる。構造として、復元経路だけが
    /// 末尾固定の `Pane::add_tab` を使い、設定を見る `Pane::add_tab_positioned` を通らない。
    #[serde(default)]
    pub new_tab_position: Option<String>,
    /// 起動時にどこを開くか（#1472）。`"restore"`（前回のセッションを復元・既定）/
    /// `"folder"`（[`startup_folder`](Self::startup_folder) の固定フォルダー）/
    /// `"home"`（ホーム画面 #681）。読み取りは [`AppConfig::startup_location`] を使う。
    ///
    /// `new_tab_location` と同じく enum ではなく文字列で持つ（未知の値で config 全体が
    /// 既定へ落ちるのを避けるため）。未設定・未知の値はいずれも既定＝前回のセッションを
    /// 復元する（＝**現行挙動**）。
    #[serde(default)]
    pub startup_location: Option<String>,
    /// [`startup_location`](Self::startup_location) が `"folder"` のときに開く場所（#1472）。
    /// [`crate::domain::virtual_path::VirtualPath::from_string`] が解釈できる 1 個のパス文字列。
    ///
    /// `"folder"` なのにここが未設定／空のときは**モードごと既定（復元）へ倒す**——行き先の
    /// 無い「固定フォルダー」は起動のたびに `C:\` を開くだけで、利用者が選んだ意味を持たない。
    /// この判断は [`AppConfig::startup_location`] 1 か所が持ち、下流はその組み合わせを
    /// 受け取らない。
    #[serde(default)]
    pub startup_folder: Option<String>,
    /// アクティブタブを閉じたあと、どのタブをアクティブにするか（#1992）。
    /// `"right"`（右のタブ・既定＝現行挙動）/ `"left"` / `"first"` / `"last"` /
    /// `"recent"`（直前にアクティブだったタブ）。読み取りは
    /// [`AppConfig::close_tab_focus`] を使う。
    ///
    /// `new_tab_location` と同じく enum ではなく文字列で持つ（未知の値で config 全体が
    /// 既定へ落ちるのを避けるため）。未設定・未知の値はいずれも既定＝右のタブ。
    #[serde(default)]
    pub close_tab_focus: Option<String>,
}

/// [`WindowConfig::new_tab_location`] の値: カレントパス（既定）。
pub const NEW_TAB_LOCATION_CURRENT: &str = "current";
/// [`WindowConfig::new_tab_location`] の値: ホーム画面（`home://`, #681）。
pub const NEW_TAB_LOCATION_HOME: &str = "home";

/// [`WindowConfig::new_tab_find_existing`] の値: 合流しない（常に新規タブ・既定）。
pub const NEW_TAB_FIND_EXISTING_NEVER: &str = "never";
/// [`WindowConfig::new_tab_find_existing`] の値: **そのペインの**タブから探して合流する。
pub const NEW_TAB_FIND_EXISTING_PANE: &str = "pane";

/// [`WindowConfig::new_tab_position`] の値: 末尾へ足す（既定・現行挙動）。
pub const NEW_TAB_POSITION_END: &str = "end";
/// [`WindowConfig::new_tab_position`] の値: アクティブタブの右隣へ挿す。
pub const NEW_TAB_POSITION_ADJACENT: &str = "adjacent";

/// [`WindowConfig::startup_location`] の値: 前回のセッションを復元する（既定・現行挙動）。
pub const STARTUP_LOCATION_RESTORE: &str = "restore";
/// [`WindowConfig::startup_location`] の値: 固定フォルダー（`startup_folder`）を開く。
pub const STARTUP_LOCATION_FOLDER: &str = "folder";
/// [`WindowConfig::startup_location`] の値: ホーム画面（`home://`, #681）を開く。
pub const STARTUP_LOCATION_HOME: &str = "home";

/// [`WindowConfig::close_tab_focus`] の値: 右のタブ（既定・現行挙動）。
pub const CLOSE_TAB_FOCUS_RIGHT: &str = "right";
/// [`WindowConfig::close_tab_focus`] の値: 左のタブ。
pub const CLOSE_TAB_FOCUS_LEFT: &str = "left";
/// [`WindowConfig::close_tab_focus`] の値: 先頭のタブ。
pub const CLOSE_TAB_FOCUS_FIRST: &str = "first";
/// [`WindowConfig::close_tab_focus`] の値: 末尾のタブ。
pub const CLOSE_TAB_FOCUS_LAST: &str = "last";
/// [`WindowConfig::close_tab_focus`] の値: 直前にアクティブだったタブ。
pub const CLOSE_TAB_FOCUS_RECENT: &str = "recent";

/// アクティブタブを閉じたあとの落とし先（#1992）。綴りの解釈は
/// [`AppConfig::close_tab_focus`] だけが持つ。
///
/// **どれを選んでも「残っているタブ」の中から選ぶ**——一括クローズでは基準の隣が一緒に
/// 消えることがあるため、規則は「その向きで最初に**生存している**タブ」になる。実際の
/// 選択は `tab_ops::next_active_after_close` 1 か所が行う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloseTabFocus {
    /// 右（後ろ）で最初に残るタブ。無ければ左へ回る（既定・現行挙動）。
    #[default]
    Right,
    /// 左（手前）で最初に残るタブ。無ければ右へ回る。
    Left,
    /// 残っているタブのうち最も先頭に近いもの。
    First,
    /// 残っているタブのうち最も末尾に近いもの。
    Last,
    /// 直前にアクティブだったタブ（活性化履歴が新しい順で最初に残るもの）。
    /// 履歴に残るタブが無ければ [`Right`](Self::Right) と同じ規則へ倒す。
    Recent,
}

/// 新規タブをタブ列のどこへ挿すか（#1994）。綴りの解釈は [`AppConfig::new_tab_position`]
/// だけが持つ。
///
/// **選ぶのは挿し先だけで、「どのタブがアクティブになるか」は変えない。** 前面で開く経路
/// （`Ctrl+Insert` / タブバーの + / IPC / タブの複製）は開いたタブへ移り、背景タブ（#1418）は
/// 手元を動かさない——どちらも挿す位置に関わらず従来どおり。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NewTabPosition {
    /// タブ列の末尾へ足す（既定・現行挙動）。
    #[default]
    End,
    /// アクティブタブの右隣へ挿す。**同じタブから連続して開いたときは開いた順に右へ並ぶ**——
    /// 毎回その隣へ挿すと開いた順と並びが逆になるため、直前に挿したタブを覚えて
    /// その右へ続ける（規則は `presentation::components::pane::adjacent_insert_index`）。
    Adjacent,
}

/// 起動時に開く場所（#1472）。綴りの解釈は [`AppConfig::startup_location`] だけが持ち、
/// ここへ届くのは**成立している組み合わせだけ**になる。
///
/// [`Folder`](Self::Folder) が行き先を抱えているのは、「固定フォルダーを選んだが行き先が空」
/// という状態を下流で表現できなくするため。消費側（起動時のペイン構築）が `startup_folder` を
/// 読み直すと、そこで空文字の倒し方をもう一度決めることになり、判断が 2 か所へ散る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupLocation<'a> {
    /// 前回終了時のペイン／タブを復元する（既定・現行挙動）。
    Restore,
    /// 固定フォルダーをタブ 1 枚で開く。中身は空でない生のパス文字列。
    Folder(&'a str),
    /// ホーム画面（`home://`）をタブ 1 枚で開く。
    Home,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            x: 100, // Default position
            y: 100,
            width: 1024,
            height: 768,
            is_maximized: false,
            is_dual_pane: false,
            show_tree_view: true,
            show_toolbar: true,
            show_folder_bar: false,
            show_status_bar: true,
            splitter_pos: None,
            tree_splitter_pos: None,
            left_pane_path: None,
            right_pane_path: None,
            left_tabs: None,
            left_active_tab_index: None,
            left_locked_tabs: None,
            right_tabs: None,
            right_active_tab_index: None,
            right_locked_tabs: None,
            preview_visible: false,
            preview_width: None,
            side_pane_tab: SidePaneTab::Preview,
            preview_floating: false,
            preview_window_topmost: true,
            preview_window_bounds: None,
            collapsed_tree_sections: None,
            expanded_tree_nodes: None,
            new_tab_location: None,
            new_tab_find_existing: None,
            new_tab_position: None,
            startup_location: None,
            startup_folder: None,
            close_tab_focus: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(config: AppConfig) -> AppConfig {
        let toml_str = toml::to_string(&config).expect("Failed to serialize AppConfig to TOML");
        toml::from_str(&toml_str).expect("Failed to deserialize AppConfig from TOML")
    }

    fn roundtrip_single_folder(path: &str) -> RegisteredFolder {
        let config = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new(path.to_string())]),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, path);
        folders.into_iter().next().unwrap()
    }

    #[test]
    fn test_window_config_default() {
        // WindowConfig のデフォルト値が期待通りであることを確認
        let config = WindowConfig::default();
        assert_eq!(config.x, 100);
        assert_eq!(config.y, 100);
        assert_eq!(config.width, 1024);
        assert_eq!(config.height, 768);
        assert!(!config.is_maximized);
        assert!(!config.is_dual_pane);
        assert!(config.show_tree_view);
        // #1505: バーは既定で表示。ここが false だと、更新しただけの利用者から
        // ツールバーとステータスバーが黙って消える。
        assert!(config.show_toolbar);
        assert!(!config.show_folder_bar);
        assert!(config.show_status_bar);
        assert_eq!(config.splitter_pos, None);
        assert_eq!(config.left_pane_path, None);
        assert_eq!(config.right_pane_path, None);
        assert_eq!(config.left_tabs, None);
        assert_eq!(config.left_active_tab_index, None);
        assert_eq!(config.right_tabs, None);
        assert_eq!(config.right_active_tab_index, None);
        // 既定は「折りたたみ無し」＝全セクション展開 (#659)
        assert_eq!(config.collapsed_tree_sections, None);
        // 既定は未設定＝ノードの展開状態を復元しない (#1456)
        assert_eq!(config.expanded_tree_nodes, None);
        // 既定は未設定＝カレントパスで新規タブを開く (#1261)
        assert_eq!(config.new_tab_location, None);
        // 既定は未設定＝既存タブへ合流せず常に新規タブを作る (#1712)
        assert_eq!(config.new_tab_find_existing, None);
        // 既定は未設定＝前回のセッションを復元する (#1472)
        assert_eq!(config.startup_location, None);
        assert_eq!(config.startup_folder, None);
    }

    /// サイドペインのタブ（#1507）。既定はプレビュー（従来の挙動）、`"details"` を読め、
    /// キーの無い旧 config も読め、書き出して読み戻しても保たれる。
    #[test]
    fn window_config_side_pane_tab_roundtrip() {
        assert_eq!(WindowConfig::default().side_pane_tab, SidePaneTab::Preview);

        let details: AppConfig = toml::from_str(
            "[window]
side_pane_tab = \"details\"
",
        )
        .expect("side_pane_tab = \"details\" must parse");
        assert_eq!(details.window.side_pane_tab, SidePaneTab::Details);

        // キー欠落の旧 config は他のフィールドの既定を壊さずプレビューになる。
        let legacy: AppConfig = toml::from_str(
            "[window]
preview_visible = true
",
        )
        .expect("legacy config");
        assert_eq!(legacy.window.side_pane_tab, SidePaneTab::Preview);
        assert_eq!(legacy.window.width, 1024);

        let mut config = AppConfig::default();
        config.window.side_pane_tab = SidePaneTab::Details;
        assert_eq!(roundtrip(config).window.side_pane_tab, SidePaneTab::Details);
    }

    /// フローティングプレビュー（#1443）の設定。旧 config（キー無し）は floating=false・
    /// topmost=true・bounds=None。topmost にフィールド単位 default を付けると落ちる。
    #[test]
    fn preview_window_settings_default_for_a_legacy_config() {
        let legacy: AppConfig = toml::from_str(
            "[window]
preview_visible = true
",
        )
        .expect("legacy config");
        assert!(!legacy.window.preview_floating);
        assert!(legacy.window.preview_window_topmost);
        assert_eq!(legacy.window.preview_window_bounds, None);
    }

    #[test]
    fn preview_window_settings_survive_a_roundtrip() {
        let mut config = AppConfig::default();
        config.window.preview_floating = true;
        config.window.preview_window_topmost = false;
        let bounds = PreviewWindowBounds {
            x: -1200,
            y: 40,
            width: 640,
            height: 480,
        };
        config.window.preview_window_bounds = Some(bounds);
        let back = roundtrip(config).window;
        assert!(back.preview_floating);
        assert!(!back.preview_window_topmost);
        assert_eq!(back.preview_window_bounds, Some(bounds));
    }

    /// 新規タブの初期表示（#1261）。既定はカレントパスで、`"home"` のときだけホームになる。
    #[test]
    fn test_new_tab_opens_home_defaults_to_false() {
        assert!(!AppConfig::default().new_tab_opens_home());

        let config = AppConfig {
            window: WindowConfig {
                new_tab_location: Some(NEW_TAB_LOCATION_HOME.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(config.new_tab_opens_home());
        // TOML 往復で設定が保たれる（再起動後も効く）。
        assert!(roundtrip(config).new_tab_opens_home());
    }

    /// 明示された `"current"` と、未知の値はどちらも既定（カレントパス）へ倒す。
    /// 未知の値で config 全体がデフォルトへ落ちないことも併せて確かめる。
    #[test]
    fn test_new_tab_location_unknown_value_falls_back_to_current() {
        for value in [NEW_TAB_LOCATION_CURRENT, "Home", "desktop", ""] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
new_tab_location = "{value}"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert!(
                !loaded.new_tab_opens_home(),
                "{value:?} should fall back to the current path"
            );
            // 未知の値でも他のキーは生きている（全体フォールバックしていない）。
            assert_eq!(loaded.window.width, 1024);
        }
    }

    /// 既存タブへの合流（#1712）。既定は無効で、`"pane"` のときだけ有効になる。
    #[test]
    fn test_new_tab_finds_existing_defaults_to_false() {
        assert!(!AppConfig::default().new_tab_finds_existing());

        let config = AppConfig {
            window: WindowConfig {
                new_tab_find_existing: Some(NEW_TAB_FIND_EXISTING_PANE.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(config.new_tab_finds_existing());
        // TOML 往復で設定が保たれる（再起動後も効く）。
        assert!(roundtrip(config).new_tab_finds_existing());
    }

    /// 明示された `"never"` と、未知の値はどちらも既定（常に新規タブ）へ倒す（#1712）。
    /// 未知の値で config 全体がデフォルトへ落ちないことも併せて確かめる（#1261 と同型）。
    #[test]
    fn test_new_tab_find_existing_unknown_value_falls_back_to_never() {
        for value in [NEW_TAB_FIND_EXISTING_NEVER, "Pane", "all-panes", "true", ""] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
new_tab_find_existing = "{value}"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert!(
                !loaded.new_tab_finds_existing(),
                "{value:?} should fall back to always opening a new tab"
            );
            // 未知の値でも他のキーは生きている（全体フォールバックしていない）。
            assert_eq!(loaded.window.width, 1024);
        }
    }

    /// 新規タブの挿入位置（#1994）。既定は末尾＝現行挙動で、`"adjacent"` のときだけ
    /// アクティブタブの右隣へ挿す。
    #[test]
    fn test_new_tab_position_defaults_to_end() {
        assert_eq!(
            AppConfig::default().new_tab_position(),
            NewTabPosition::End,
            "未設定は末尾（現行挙動）"
        );

        let config = AppConfig {
            window: WindowConfig {
                new_tab_position: Some(NEW_TAB_POSITION_ADJACENT.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(config.new_tab_position(), NewTabPosition::Adjacent);
        // TOML 往復で設定が保たれる（再起動後も効く）。
        assert_eq!(
            roundtrip(config).new_tab_position(),
            NewTabPosition::Adjacent
        );
    }

    /// 明示された `"end"` と、未知の値はどちらも既定（末尾）へ倒す（#1994）。
    /// 未知の値で config 全体がデフォルトへ落ちないことも併せて確かめる（#1712 と同型）。
    #[test]
    fn test_new_tab_position_unknown_value_falls_back_to_end() {
        for value in [
            NEW_TAB_POSITION_END,
            "Adjacent",
            "next",
            "right",
            "true",
            "",
        ] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
new_tab_position = "{value}"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert_eq!(
                loaded.new_tab_position(),
                NewTabPosition::End,
                "{value:?} should fall back to appending at the end"
            );
            // 未知の値でも他のキーは生きている（全体フォールバックしていない）。
            assert_eq!(loaded.window.width, 1024);
        }
    }

    /// 表示中フォルダーが消えたときの動作（#1991）。既定は祖先へ移る＝#552 からの現行挙動で、
    /// `"close-tab"` のときだけタブを閉じる。
    #[test]
    fn test_closes_tab_when_folder_gone_defaults_to_false() {
        assert!(!AppConfig::default().closes_tab_when_folder_gone());
        // `[watch]` セクションごと無い旧 config も既定側。
        assert!(
            !AppConfig {
                watch: Some(WatchConfig::default()),
                ..Default::default()
            }
            .closes_tab_when_folder_gone(),
            "セクションはあるがキーが無い config も既定側"
        );

        let config = AppConfig {
            watch: Some(WatchConfig {
                on_folder_gone: Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB.to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(config.closes_tab_when_folder_gone());
        // TOML 往復で設定が保たれる（再起動後も効く）。
        assert!(roundtrip(config).closes_tab_when_folder_gone());
    }

    /// 明示された `"ancestor"` と、未知の値はどちらも既定（祖先へ移る）へ倒す（#1991）。
    /// 未知の値で config 全体がデフォルトへ落ちないことも併せて確かめる（#1712 と同型）。
    #[test]
    fn test_on_folder_gone_unknown_value_falls_back_to_ancestor() {
        for value in [
            WATCH_ON_FOLDER_GONE_ANCESTOR,
            "Close-Tab",
            "close_tab",
            "true",
            "",
        ] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true

[watch]
debounce_ms = 300
on_folder_gone = "{value}"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert!(
                !loaded.closes_tab_when_folder_gone(),
                "{value:?} should fall back to moving to the nearest ancestor"
            );
            // 未知の値でも他のキーは生きている（全体フォールバックしていない）。
            assert_eq!(loaded.window.width, 1024);
            assert_eq!(
                loaded.watch.as_ref().and_then(|w| w.debounce_ms),
                Some(300),
                "同じ `[watch]` の他のキーも生きている"
            );
        }
    }

    /// 起動時に開く場所（#1472）。既定は「前回のセッションを復元」＝現行挙動で、
    /// 選ばれた 3 値がそれぞれ TOML を往復して効き続けること。
    #[test]
    fn test_startup_location_defaults_to_restore() {
        assert_eq!(
            AppConfig::default().startup_location(),
            StartupLocation::Restore
        );

        let cases: [(&str, Option<&str>, StartupLocation<'_>); 3] = [
            (STARTUP_LOCATION_RESTORE, None, StartupLocation::Restore),
            (
                STARTUP_LOCATION_FOLDER,
                Some("D:\\work"),
                StartupLocation::Folder("D:\\work"),
            ),
            (STARTUP_LOCATION_HOME, None, StartupLocation::Home),
        ];
        for (location, folder, expected) in cases {
            let config = AppConfig {
                window: WindowConfig {
                    startup_location: Some(location.to_string()),
                    startup_folder: folder.map(str::to_string),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(config.startup_location(), expected, "{location:?}");
            // TOML 往復で設定が保たれる（再起動後も効く）。
            let restored = roundtrip(config);
            assert_eq!(restored.startup_location(), expected, "{location:?}");
        }
    }

    /// 「固定フォルダー」を選んだのに行き先が空なら、モードごと既定（復元）へ倒す（#1472）。
    ///
    /// ここで倒しておかないと、消費側が「行き先の無い固定フォルダー」を受け取り、空文字の
    /// 扱いをもう一度決めることになる（判断が 2 か所へ散る）。
    #[test]
    fn test_startup_folder_without_a_destination_falls_back_to_restore() {
        for folder in [None, Some(""), Some("   ")] {
            let config = AppConfig {
                window: WindowConfig {
                    startup_location: Some(STARTUP_LOCATION_FOLDER.to_string()),
                    startup_folder: folder.map(str::to_string),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(
                config.startup_location(),
                StartupLocation::Restore,
                "{folder:?} should fall back to restoring the previous session"
            );
        }
    }

    /// 未知の値は既定（復元）へ倒し、**config 全体をデフォルトへ落とさない**（#1261 と同型）。
    #[test]
    fn test_startup_location_unknown_value_falls_back_to_restore() {
        for value in [STARTUP_LOCATION_RESTORE, "Home", "last-session", "true", ""] {
            let toml_str = format!(
                r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
startup_location = "{value}"
startup_folder = "D:\\work"
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert_eq!(
                loaded.startup_location(),
                StartupLocation::Restore,
                "{value:?} should fall back to restoring the previous session"
            );
            // 未知の値でも他のキーは生きている（全体フォールバックしていない）。
            assert_eq!(loaded.window.width, 1024);
        }
    }

    /// 前回の圧縮形式（#866）が TOML を往復すること。全形式で確かめるので、形式を足したら
    /// この検証も自動で広がる。
    #[test]
    fn test_last_compress_format_roundtrip() {
        for format in ArchiveFormat::ALL {
            let config = AppConfig {
                last_compress_format: Some(format.config_key().to_string()),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                loaded.last_compress_format(),
                *format,
                "{format:?} が TOML を往復しない"
            );
        }
    }

    /// 展開の「単一フォルダーの階層を作らない」（#1364）が TOML を往復し、**未設定は偽**。
    ///
    /// 既定を偽にしてあるのは従来の挙動がそちらだから。ここが真へ倒れると、設定を触っていない
    /// 利用者の展開結果が黙って 1 階層浅くなる。
    #[test]
    fn test_last_extract_skip_single_root_roundtrip() {
        assert!(
            !AppConfig::default().last_extract_skip_single_root(),
            "未設定は「作る」（従来どおり）"
        );

        for value in [true, false] {
            let config = AppConfig {
                last_extract_skip_single_root: Some(value),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                loaded.last_extract_skip_single_root(),
                value,
                "{value} が TOML を往復しない"
            );
        }
    }

    /// 作成後にフォルダーを開くか（#1483）が TOML を往復し、**未設定は偽**。
    ///
    /// 既定を偽にしてあるのは従来の挙動がそちらだから。ここが真へ倒れると、設定を触っていない
    /// 利用者の `K` が、名前を打っただけのつもりで別のフォルダーへ移動してしまう。
    #[test]
    fn test_last_create_dir_enter_created_roundtrip() {
        assert!(
            !AppConfig::default().last_create_dir_enter_created(),
            "未設定は「開かない」（従来どおり）"
        );

        for value in [true, false] {
            let config = AppConfig {
                last_create_dir_enter_created: Some(value),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                loaded.last_create_dir_enter_created(),
                value,
                "{value} が TOML を往復しない"
            );
        }
    }

    /// 未設定・未知の値はどちらも既定（ZIP）へ倒し、**他のキーを巻き添えにしない**。
    /// `Option<String>` で持っている理由そのものの検証。
    #[test]
    fn test_last_compress_format_unknown_value_falls_back_to_zip() {
        assert_eq!(
            AppConfig::default().last_compress_format(),
            ArchiveFormat::Zip,
            "未設定は ZIP"
        );

        for value in ["rar", "ZIP", "", "tar.lz4"] {
            let toml_str = format!(
                r#"
last_compress_format = "{value}"

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert_eq!(
                loaded.last_compress_format(),
                ArchiveFormat::Zip,
                "{value:?} は既定へ倒すべき"
            );
            assert_eq!(
                loaded.window.width, 1024,
                "{value:?}: 全体フォールバック禁止"
            );
        }
    }

    /// 一括リネームのプリセット（#1452）が TOML を往復する。
    #[test]
    fn test_batch_rename_presets_roundtrip() {
        let config = AppConfig {
            batch_rename_presets: Some(vec![
                BatchRenamePresetConfig {
                    name: Some("写真の連番".to_string()),
                    operation: Some("sequence".to_string()),
                    seq_prefix: Some("photo_".to_string()),
                    seq_start: Some(1),
                    seq_width: Some(3),
                    ..BatchRenamePresetConfig::default()
                },
                BatchRenamePresetConfig {
                    name: Some("空白をアンダースコアへ".to_string()),
                    operation: Some("replace".to_string()),
                    search: Some(" ".to_string()),
                    replace: Some("_".to_string()),
                    extension_scope: Some("full-name".to_string()),
                    ignore_case: Some(true),
                    ..BatchRenamePresetConfig::default()
                },
            ]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(
            loaded.batch_rename_presets, config.batch_rename_presets,
            "プリセットが TOML を往復しない"
        );
    }

    /// 未設定は「登録 0 件」。手で書いた最小限の登録も**他のキーを巻き添えにせず**読める。
    ///
    /// 選択肢を `Option<String>` で持っている理由そのものの検証（#1446）。未知の綴りが
    /// 1 つあるだけで `AppConfig` 全体が既定へ落ちると、次の保存で原本が消える。
    #[test]
    fn test_batch_rename_presets_tolerate_partial_and_unknown_entries() {
        assert_eq!(
            AppConfig::default().batch_rename_presets,
            None,
            "未設定は None（登録 0 件）"
        );

        let toml_str = r#"
[[batch_rename_presets]]
name = "名前だけ"

[[batch_rename_presets]]
name = "未知の綴り"
operation = "teleport"
search_mode = "fuzzy"
pad_target = "middle"

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#;
        let loaded: AppConfig = toml::from_str(toml_str).expect("未知の綴りでも解析できるべき");
        let presets = loaded.batch_rename_presets.expect("登録が読めるべき");
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name.as_deref(), Some("名前だけ"));
        // 書かれていない項目は None のまま（読み替え側が既定へ倒す）。
        assert_eq!(presets[0].operation, None);
        // 未知の綴りも文字列として素通しする（捨てるのも既定へ倒すのも読み替え側の仕事）。
        assert_eq!(presets[1].operation.as_deref(), Some("teleport"));
        assert_eq!(loaded.window.width, 1024, "全体フォールバック禁止");
    }

    /// パターンマークのプリセット（#1487）が TOML を往復する。
    #[test]
    fn test_mark_pattern_presets_roundtrip() {
        let config = AppConfig {
            mark_pattern_presets: Some(vec![
                MarkPatternPresetConfig {
                    name: Some("画像だけ".to_string()),
                    pattern: Some("-F *.jpg;*.png".to_string()),
                },
                MarkPatternPresetConfig {
                    name: Some("連番の写真".to_string()),
                    pattern: Some(r"m/^img\d+\.jpg$/".to_string()),
                },
            ]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(
            loaded.mark_pattern_presets, config.mark_pattern_presets,
            "プリセットが TOML を往復しない"
        );
    }

    /// 未設定は「登録 0 件」。パターンを欠く登録も**他のキーを巻き添えにせず**読める。
    ///
    /// 中身を解析結果へ分解せず生の 1 行で持っている理由そのものの検証（#1487）。書式が
    /// 読めない登録が 1 つあっても、config の解析は落ちず一覧は開ける。
    #[test]
    fn test_mark_pattern_presets_tolerate_partial_and_unreadable_entries() {
        assert_eq!(
            AppConfig::default().mark_pattern_presets,
            None,
            "未設定は None（登録 0 件）"
        );

        let toml_str = r#"
[[mark_pattern_presets]]
name = "名前だけ"

[[mark_pattern_presets]]
name = "閉じていない正規表現"
pattern = "m/^img"

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#;
        let loaded: AppConfig = toml::from_str(toml_str).expect("書式が読めなくても解析できるべき");
        let presets = loaded.mark_pattern_presets.expect("登録が読めるべき");
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name.as_deref(), Some("名前だけ"));
        assert_eq!(presets[0].pattern(), "", "書かれていない項目は空文字");
        // 実行できない書式も文字列として素通しする（読めるかを決めるのは実行時）。
        assert_eq!(presets[1].pattern(), "m/^img");
        assert_eq!(loaded.window.width, 1024, "全体フォールバック禁止");
    }

    /// 保存可能フィルターのプリセット（#1451）が TOML を往復する。
    #[test]
    fn test_saved_filters_roundtrip() {
        let config = AppConfig {
            saved_filters: Some(vec![
                SavedFilterConfig {
                    name: Some("大きい画像".to_string()),
                    query: Some("*.jpg size:>=1MB".to_string()),
                },
                SavedFilterConfig {
                    name: Some("最近の更新".to_string()),
                    query: Some("after:2026-01-01".to_string()),
                },
            ]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(
            loaded.saved_filters, config.saved_filters,
            "プリセットが TOML を往復しない"
        );
    }

    /// 未設定は「登録 0 件」。既存の（`saved_filters` を持たない）設定ファイルが読める。
    #[test]
    fn test_saved_filters_tolerate_missing_section() {
        assert_eq!(
            AppConfig::default().saved_filters,
            None,
            "未設定は None（登録 0 件）"
        );

        let toml_str = r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#;
        let loaded: AppConfig =
            toml::from_str(toml_str).expect("saved_filters を欠く既存設定が読めるべき");
        assert_eq!(loaded.saved_filters, None);
        assert_eq!(loaded.window.width, 1024, "全体フォールバック禁止");
    }

    /// 圧縮レベル（#1454）も設定として TOML を往復する。
    #[test]
    fn test_last_compress_level_roundtrip() {
        for level in CompressionLevel::ALL {
            let config = AppConfig {
                last_compress_level: Some(level.config_key().to_string()),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let loaded: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                loaded.last_compress_level(),
                *level,
                "{level:?} が TOML を往復しない"
            );
        }
    }

    /// 未設定・未知の値はどちらも既定（標準）へ倒し、**他のキーを巻き添えにしない**。
    /// `last_compress_format` と同じ理由で `Option<String>` にしてある。
    #[test]
    fn test_last_compress_level_unknown_value_falls_back_to_normal() {
        assert_eq!(
            AppConfig::default().last_compress_level(),
            CompressionLevel::Normal,
            "未設定は標準"
        );

        for value in ["ultra", "Best", "", "9"] {
            let toml_str = format!(
                r#"
last_compress_level = "{value}"

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#
            );
            let loaded: AppConfig =
                toml::from_str(&toml_str).unwrap_or_else(|e| panic!("{value:?} should parse: {e}"));
            assert_eq!(
                loaded.last_compress_level(),
                CompressionLevel::Normal,
                "{value:?} は既定へ倒すべき"
            );
            assert_eq!(
                loaded.window.width, 1024,
                "{value:?}: 全体フォールバック禁止"
            );
        }
    }

    /// 折りたたみセクション一覧が TOML を往復しても順序込みで保たれること (#659)。
    #[test]
    fn test_collapsed_tree_sections_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                collapsed_tree_sections: Some(vec![
                    "drives://".to_string(),
                    "cloud://".to_string(),
                ]),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(
            loaded.window.collapsed_tree_sections,
            Some(vec!["drives://".to_string(), "cloud://".to_string()])
        );
    }

    /// 「全セクション展開」を空 Vec として明示保存しても往復すること (#659)。
    #[test]
    fn test_collapsed_tree_sections_empty_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                collapsed_tree_sections: Some(Vec::new()),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(loaded.window.collapsed_tree_sections, Some(Vec::new()));
    }

    /// 当該キーを持たない旧 config は `None`（＝全展開）へフォールバックすること (#659)。
    /// `None` は TOML へ書き出されないため、既定 config の直列化がそのまま旧形式になる。
    #[test]
    fn test_collapsed_tree_sections_absent_in_old_config() {
        let toml_str =
            toml::to_string(&AppConfig::default()).expect("failed to serialize AppConfig");
        assert!(
            !toml_str.contains("collapsed_tree_sections"),
            "None は TOML へ書き出されない前提: {toml_str}"
        );

        let loaded: AppConfig = toml::from_str(&toml_str).expect("failed to deserialize AppConfig");
        assert_eq!(loaded.window.collapsed_tree_sections, None);
    }

    /// 展開中ノード一覧が TOML を往復しても**順序込みで**保たれること (#1456)。
    ///
    /// 順序は装飾ではない——復元は祖先から順に開く前提なので、浅い順が崩れると
    /// 上限で切ったときに祖先を失った枝が残る。
    #[test]
    fn test_expanded_tree_nodes_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                expanded_tree_nodes: Some(vec![
                    "C:\\".to_string(),
                    r"C:\Users".to_string(),
                    r"C:\Users\foo".to_string(),
                ]),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(
            loaded.window.expanded_tree_nodes,
            Some(vec![
                "C:\\".to_string(),
                r"C:\Users".to_string(),
                r"C:\Users\foo".to_string(),
            ])
        );
    }

    /// 「1 つも展開していない」を空 Vec として明示保存しても往復すること (#1456)。
    #[test]
    fn test_expanded_tree_nodes_empty_roundtrip() {
        let config = AppConfig {
            window: WindowConfig {
                expanded_tree_nodes: Some(Vec::new()),
                ..Default::default()
            },
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(loaded.window.expanded_tree_nodes, Some(Vec::new()));
    }

    /// 当該キーを持たない旧 config は `None`（＝復元しない）へフォールバックすること (#1456)。
    #[test]
    fn test_expanded_tree_nodes_absent_in_old_config() {
        let toml_str =
            toml::to_string(&AppConfig::default()).expect("failed to serialize AppConfig");
        assert!(
            !toml_str.contains("expanded_tree_nodes"),
            "None は TOML へ書き出されない前提: {toml_str}"
        );

        let loaded: AppConfig = toml::from_str(&toml_str).expect("failed to deserialize AppConfig");
        assert_eq!(loaded.window.expanded_tree_nodes, None);
    }

    #[test]
    fn test_app_config_serialization() {
        // AppConfig がシリアライズ・デシリアライズ可能であることを確認
        let config = AppConfig::default();
        let loaded = roundtrip(config.clone());

        assert_eq!(loaded.window.width, config.window.width);
        assert_eq!(loaded.window.height, config.window.height);
        assert_eq!(loaded.window.splitter_pos, config.window.splitter_pos);
    }

    #[test]
    fn test_theme_config_default() {
        let config = ThemeConfig::default();
        // Since it derives Default, string defaults to empty
        assert_eq!(config.mode, "");
        assert_eq!(config.font_family, None);
        assert_eq!(config.font_size, None);
        // 描画効果（#1421）の既定は空文字＝"auto"（現行どおりの自動判定）。
        assert_eq!(config.backdrop, "");
        assert_eq!(config.animations, "");
        assert!(config.backdrop_allowed());
        assert!(config.animations_allowed());
    }

    #[test]
    fn test_app_config_with_theme() {
        let config = AppConfig {
            theme: Some(ThemeConfig {
                mode: "dark".to_string(),
                font_family: Some("Consolas".to_string()),
                font_size: Some(12),
                ..Default::default()
            }),
            ..Default::default()
        };

        let loaded = roundtrip(config);

        let theme = loaded.theme.expect("Theme should be present");
        assert_eq!(theme.mode, "dark");
        assert_eq!(theme.font_family, Some("Consolas".to_string()));
        assert_eq!(theme.font_size, Some(12));
    }

    /// 描画効果（#1421）で無効になるのは `"off"` だけ。大小文字は無視し、それ以外の綴りは
    /// すべて自動判定（`"auto"`）へ倒す——`mode` が未知の文字列を `System` へ倒すのと同じ規約で、
    /// 綴りを間違えた 1 行が「効果が消えた」に化けないようにする。
    #[test]
    fn theme_effects_are_only_disabled_by_off() {
        for (value, allowed) in [
            ("", true),
            ("auto", true),
            ("AUTO", true),
            ("on", true),
            ("なんでもない値", true),
            ("off", false),
            ("OFF", false),
            ("Off", false),
        ] {
            let config = ThemeConfig {
                backdrop: value.to_string(),
                animations: value.to_string(),
                ..Default::default()
            };
            assert_eq!(
                config.backdrop_allowed(),
                allowed,
                "backdrop = {value:?} の解決"
            );
            assert_eq!(
                config.animations_allowed(),
                allowed,
                "animations = {value:?} の解決"
            );
        }
    }

    /// 2 つの効果は独立している（片方を切っても、もう片方は自動判定のまま）。
    #[test]
    fn theme_effects_are_independent_of_each_other() {
        let config = ThemeConfig {
            backdrop: "off".to_string(),
            ..Default::default()
        };
        assert!(!config.backdrop_allowed());
        assert!(config.animations_allowed());
    }

    /// `[theme]` に描画効果だけを書いた設定ファイルが**実 `load()` 経路**（`toml::Value::try_into`）を
    /// 通り、書いた値がそのまま効く。
    ///
    /// `ThemeConfig` は非 `Option` のフィールドを増やしたので、コンテナの `#[serde(default)]`
    /// （#1289）が外れていると `mode` を書いていないこのファイルで `AppConfig` 全体が既定へ落ちる。
    /// 「デシリアライズが成功したか」ではなく**書いた値が読めたか**を見る。
    #[test]
    fn theme_effects_survive_a_config_file_without_the_other_theme_keys() {
        let toml_str = r#"
version = 1
language = "ja"

[theme]
backdrop = "off"
animations = "off"
"#;
        let value: toml::Value = toml::from_str(toml_str).expect("TOML として読めること");
        let config: AppConfig = value.try_into().expect("AppConfig へ変換できること");

        assert_eq!(
            config.language,
            Some("ja".to_string()),
            "他のキーが既定へ落ちていない"
        );
        let theme = config.theme.expect("[theme] が読めること");
        assert!(!theme.backdrop_allowed());
        assert!(!theme.animations_allowed());
        assert_eq!(theme.mode, "", "書いていないキーはそのフィールドだけが既定");
    }

    /// #1430: 交互行色だけを書いた設定ファイルが**実 `load()` 経路**を通り、他のキーを既定へ
    /// 落とさない。色の上書きは書かなければ `None`（＝導出色）のまま。
    #[test]
    fn alternating_rows_survive_a_config_file_without_the_other_theme_keys() {
        let toml_str = r##"
version = 1
language = "ja"

[theme]
alternating_rows = true
alternating_row_light = "#F0F0F0"
"##;
        let value: toml::Value = toml::from_str(toml_str).expect("TOML として読めること");
        let config: AppConfig = value.try_into().expect("AppConfig へ変換できること");

        assert_eq!(
            config.language,
            Some("ja".to_string()),
            "他のキーが既定へ落ちていない"
        );
        let theme = config.theme.expect("[theme] が読めること");
        assert!(theme.alternating_rows);
        assert_eq!(theme.alternating_row_light.as_deref(), Some("#F0F0F0"));
        assert_eq!(theme.alternating_row_dark, None);
        assert!(
            theme.backdrop_allowed() && theme.animations_allowed(),
            "描画効果は書いていないので自動判定のまま"
        );
    }

    /// #1430: 既定はオフ。`[theme]` セクションごと無い設定ファイルでも読める。
    #[test]
    fn alternating_rows_default_to_off() {
        assert!(!ThemeConfig::default().alternating_rows);
        let config: AppConfig = toml::from_str("version = 1").expect("deserialize");
        assert!(config.theme.is_none_or(|t| !t.alternating_rows));
    }

    /// #1430: TOML 往復で設定が保たれる（再起動後も効く）。
    ///
    /// `alternating_rows` は `Option<bool>` ではなく素の `bool` なので、**オフも必ず書き出される**
    /// ——オンからオフへ戻したときにキーごと消えて旧 `true` が生き残る事故（#1429 が
    /// `Some(false)` を明示的に書いて避けているもの）が型の側で起こり得ない。
    #[test]
    fn test_alternating_rows_toml_roundtrip() {
        for on in [true, false] {
            let config = AppConfig {
                theme: Some(ThemeConfig {
                    alternating_rows: on,
                    alternating_row_dark: Some("#343434".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            assert!(
                toml_str.contains(&format!("alternating_rows = {on}")),
                "オフでもキーが残ること: {toml_str}"
            );
            let parsed = roundtrip(config);
            let theme = parsed.theme.expect("[theme] が残る");
            assert_eq!(theme.alternating_rows, on);
            assert_eq!(theme.alternating_row_dark.as_deref(), Some("#343434"));
        }
    }

    #[test]
    fn test_app_config_with_language() {
        let config = AppConfig {
            language: Some("ja".to_string()),
            ..Default::default()
        };

        let loaded = roundtrip(config);

        assert_eq!(loaded.language, Some("ja".to_string()));
    }

    #[test]
    fn test_history_config_default() {
        let config = HistoryConfig::default();
        assert!(config.history.is_empty());
    }

    #[test]
    fn test_app_config_with_history() {
        let mut config = AppConfig::default();
        let history_config = HistoryConfig {
            history: vec!["C:\\test1".to_string(), "C:\\test2".to_string()],
            current_index: 1,
            input_history: vec!["C:\\input".to_string()],
            exclude_patterns: Vec::new(),
            drive_last_dirs: Default::default(),
            cursor_positions: Default::default(),
        };
        config.history = Some(history_config);
        config.registered_folders = Some(vec![RegisteredFolder::new("D:\\data".to_string())]);

        let loaded = roundtrip(config);

        let history = loaded.history.expect("History should be present");
        assert_eq!(history.history.len(), 2);
        assert_eq!(history.history[0], "C:\\test1");
        assert_eq!(history.current_index, 1);
        assert_eq!(history.input_history.len(), 1);
        assert_eq!(history.input_history[0], "C:\\input");
        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders[0].path, "D:\\data");
    }

    #[test]
    fn test_pinned_folders_toml_roundtrip() {
        // ピン留め（#657）が文字列配列として registered_folders と独立に TOML 往復できることを確認。
        let config = AppConfig {
            pinned_folders: Some(vec![
                "file://C:/Users/foo/Desktop".to_string(),
                "gdrive://root".to_string(),
            ]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        // `pinned_folders = [...]` の文字列配列 1 個（[[pinned_folders]] テーブル配列ではない）。
        assert!(
            toml_str.contains("pinned_folders = ["),
            "pinned_folders は文字列配列であるべき: {toml_str}"
        );
        let loaded = roundtrip(config);
        let pins = loaded
            .pinned_folders
            .expect("pinned_folders should be present");
        assert_eq!(
            pins,
            vec![
                "file://C:/Users/foo/Desktop".to_string(),
                "gdrive://root".to_string()
            ]
        );
        // registered_folders とは別フィールドで、混線しない。
        assert!(loaded.registered_folders.is_none());
    }

    #[test]
    fn test_pinned_folders_reads_legacy_table_array() {
        // 旧形式（[[pinned_folders]] の {path=...} テーブル配列）も path を吸収して読める。
        let toml_str = r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true

[[pinned_folders]]
path = "file://C:/Users/foo/Desktop"

[[pinned_folders]]
path = "gdrive://root"
label = "旧ラベル"
"#;
        let loaded: AppConfig = toml::from_str(toml_str).expect("legacy format should parse");
        assert_eq!(
            loaded.pinned_folders,
            Some(vec![
                "file://C:/Users/foo/Desktop".to_string(),
                "gdrive://root".to_string()
            ])
        );
    }

    #[test]
    fn test_pinned_folders_default_is_none() {
        // 既定（未初期化）は None。初回 seed 判定の基準になる。
        assert!(AppConfig::default().pinned_folders.is_none());
    }

    /// ジャンプリストの「最近」はオプトアウト（#799）。セクションごと無い旧 config でも
    /// 有効として扱い、`false` を明示したときだけ止める。
    #[test]
    fn test_jump_list_recent_enabled_defaults_to_true() {
        assert!(AppConfig::default().jump_list_recent_enabled());

        let config = AppConfig {
            jump_list: Some(JumpListConfig {
                recent_enabled: Some(false),
            }),
            ..Default::default()
        };
        assert!(!config.jump_list_recent_enabled());
        // TOML 往復で設定が保たれる。
        assert!(!roundtrip(config).jump_list_recent_enabled());
    }

    /// 常駐運用（#1441）はオプトイン。`[resident]` セクションごと無い旧 config でも
    /// トレイ格納なし・ホットキーなしとして扱う。
    #[test]
    fn test_resident_defaults_to_off() {
        assert!(!AppConfig::default().tray_enabled());
        assert_eq!(AppConfig::default().global_hotkey(), None);

        let toml_str = r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true
"#;
        let loaded: AppConfig =
            toml::from_str(toml_str).expect("config without [resident] should parse");
        assert!(!loaded.tray_enabled());
        assert_eq!(loaded.global_hotkey(), None);
    }

    #[test]
    fn test_resident_roundtrip() {
        let config = AppConfig {
            resident: Some(ResidentConfig {
                tray: Some(true),
                hotkey: Some("Ctrl+Alt+F12".to_string()),
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        assert!(loaded.tray_enabled());
        assert_eq!(loaded.global_hotkey(), Some("Ctrl+Alt+F12"));
    }

    #[test]
    fn test_global_hotkey_blank_is_none() {
        let blank = AppConfig {
            resident: Some(ResidentConfig {
                tray: None,
                hotkey: Some("   ".to_string()),
            }),
            ..Default::default()
        };
        assert_eq!(blank.global_hotkey(), None);

        let padded = AppConfig {
            resident: Some(ResidentConfig {
                tray: None,
                hotkey: Some(" Ctrl+F9 ".to_string()),
            }),
            ..Default::default()
        };
        assert_eq!(padded.global_hotkey(), Some("Ctrl+F9"));
    }

    /// `[[open_rules]]` を書いていない旧 config は「振り分けなし」＝どの項目も Windows の
    /// 関連付けで開く（#1358 以前と同じ挙動）。
    #[test]
    fn open_rules_default_to_none_without_the_key() {
        assert!(AppConfig::default().open_rules().is_empty());
        assert!(AppConfig::default().open_rules.is_none());
    }

    /// `[[open_rules]]` は TOML を往復しても並び（＝評価順）と値が変わらない（#1358）。
    #[test]
    fn open_rules_survive_a_toml_roundtrip_in_order() {
        let config = AppConfig {
            open_rules: Some(vec![
                LaunchRuleConfig {
                    patterns: Some("*.md".to_string()),
                    command: Some(r#""C:\tools\md.exe" --preview"#.to_string()),
                    commands: None,
                },
                LaunchRuleConfig {
                    patterns: Some("*.log;*.txt".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: None,
                },
            ]),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).expect("AppConfig を TOML へ書き出せること");
        assert!(toml_str.contains("[[open_rules]]"), "{toml_str}");

        let parsed = roundtrip(config.clone());
        assert_eq!(parsed.open_rules, config.open_rules);
        let rules = parsed.open_rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].patterns(), Some("*.md"));
        assert_eq!(rules[0].command(), Some(r#""C:\tools\md.exe" --preview"#));
        assert_eq!(rules[1].patterns(), Some("*.log;*.txt"));
    }

    /// パターンか前置きを欠く行は `open_rules()` が落とす（config には残す）。
    ///
    /// 理由は `viewer_rules()` と同じ——設定ダイアログは打ちかけの登録もそのまま保存できる
    /// ので、落とす判定は読み出し側の 1 か所へ寄せる。
    #[test]
    fn open_rules_drop_incomplete_entries_without_deleting_them() {
        let config = AppConfig {
            open_rules: Some(vec![
                LaunchRuleConfig {
                    patterns: Some("  ".to_string()),
                    command: Some("blank-pattern.exe".to_string()),
                    commands: None,
                },
                LaunchRuleConfig {
                    patterns: Some("*.md".to_string()),
                    command: None,
                    commands: None,
                },
                LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: None,
                },
            ]),
            ..Default::default()
        };

        let rules = config.open_rules();
        assert_eq!(rules.len(), 1, "使える行だけが残る");
        assert_eq!(rules[0].patterns(), Some("*.log"));
        assert_eq!(
            config.open_rules.as_ref().map(Vec::len),
            Some(3),
            "config からは消さない（保存したのに開き直したら無くなった、を作らない）"
        );
    }

    /// 1 行の開き先は `command` → `commands` の順に並ぶ（#1919）。空白のみの要素は落ちる。
    ///
    /// この並びがそのまま選択メニューの並びになるので、入れ替わると利用者が「1 つ目」と
    /// 思って書いたものが 2 番目に出る。
    #[test]
    fn a_launch_rule_lists_its_commands_in_written_order() {
        let rule = LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: Some("  md.exe  ".to_string()),
            commands: Some(vec![
                "  code.exe  ".to_string(),
                "   ".to_string(),
                "notepad.exe".to_string(),
            ]),
        };

        assert_eq!(rule.commands(), vec!["md.exe", "code.exe", "notepad.exe"]);
        assert_eq!(rule.command(), Some("md.exe"), "1 つ目は従来どおり引ける");
    }

    /// `command` を空にして `commands` にだけ書いた行も**使える行**（#1919）。
    ///
    /// `is_runnable` を `command` の有無で見ていると、この形が「打ちかけの行」と誤判定されて
    /// 実行時に落ち、「保存できたのに効かない」になる。
    #[test]
    fn a_rule_with_only_extra_commands_is_runnable() {
        let config = AppConfig {
            open_rules: Some(vec![
                LaunchRuleConfig {
                    patterns: Some("*.md".to_string()),
                    command: None,
                    commands: Some(vec!["code.exe".to_string()]),
                },
                LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: None,
                    commands: Some(vec!["   ".to_string()]),
                },
            ]),
            ..Default::default()
        };

        let rules = config.open_rules();
        assert_eq!(rules.len(), 1, "使える前置きが 1 件も無い行だけが落ちる");
        assert_eq!(rules[0].patterns(), Some("*.md"));
        assert_eq!(rules[0].commands(), vec!["code.exe"]);
    }

    /// `commands` は TOML を往復しても並びが変わらない（#1919）。
    ///
    /// **1 件しか書いていない行は `commands` のキーごと出ない**（`skip_serializing_if`）。
    /// 出てしまうと、#1358 のまま 1 件で使っている利用者の `config.toml` が、設定ダイアログを
    /// 開いて閉じただけで書き換わる。
    #[test]
    fn open_rules_survive_a_toml_roundtrip_with_several_commands() {
        let config = AppConfig {
            open_rules: Some(vec![
                LaunchRuleConfig {
                    patterns: Some("*.md".to_string()),
                    command: Some("md.exe".to_string()),
                    commands: Some(vec!["code.exe".to_string(), "notepad.exe".to_string()]),
                },
                LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: None,
                },
            ]),
            ..Default::default()
        };

        let toml_str = toml::to_string_pretty(&config).expect("serialize");
        assert_eq!(
            toml_str.matches("commands").count(),
            1,
            "1 件だけの行には `commands` を書かない: {toml_str}"
        );

        // 手で `commands = []` と書いた行も、意味が無いのでキーごと消える。`Option::is_none`
        // だけを見ていると、ここが `commands = []` のまま残る。
        let empty = AppConfig {
            open_rules: Some(vec![LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: Some(Vec::new()),
            }]),
            ..Default::default()
        };
        let empty_toml = toml::to_string_pretty(&empty).expect("serialize");
        assert!(
            !empty_toml.contains("commands"),
            "空配列は書き出さない: {empty_toml}"
        );

        let parsed: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed.open_rules, config.open_rules);
        let rules = parsed.open_rules();
        assert_eq!(
            rules[0].commands(),
            vec!["md.exe", "code.exe", "notepad.exe"]
        );
        assert_eq!(rules[1].commands(), vec!["tail.exe"]);
    }

    /// `patterns` を書いていない登録は絞り込みなし（#1358 以前の設定が無変更で動く）。
    /// 空白のみも未指定へ畳む。
    #[test]
    fn user_command_patterns_fold_blank_values_to_unset() {
        let cases = [
            (None, None, "キーごと無い"),
            (Some(""), None, "空文字列"),
            (Some("   "), None, "空白のみ"),
            (
                Some("  *.png;*.jpg  "),
                Some("*.png;*.jpg"),
                "前後の空白は落とす",
            ),
        ];
        for (raw, expected, desc) in cases {
            let entry = UserCommandConfig {
                name: Some("画像".to_string()),
                program: Some("view.exe".to_string()),
                patterns: raw.map(str::to_string),
                ..Default::default()
            };
            assert_eq!(entry.patterns(), expected, "{desc}");
            assert!(
                entry.is_runnable(),
                "{desc}: パターンの有無は実行可否に関わらない"
            );
        }
    }

    /// `when`（#1736）は書けば TOML 往復で保持し、未設定なら出力にキー自体が出ない
    /// （`skip_serializing_if` の番人）。
    #[test]
    fn user_command_when_round_trips_and_is_omitted_when_unset() {
        let config = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("画像".to_string()),
                program: Some("view.exe".to_string()),
                when: Some("type:image".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };

        let toml_str = toml::to_string_pretty(&config).expect("serialize");
        assert!(toml_str.contains("when"), "{toml_str}");
        assert_eq!(
            roundtrip(config).user_commands()[0].when(),
            Some("type:image")
        );

        let unset = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("いつでも".to_string()),
                program: Some("tool.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let unset_toml = toml::to_string_pretty(&unset).expect("serialize");
        assert!(
            !unset_toml.contains("when"),
            "未設定なら書き出さない: {unset_toml}"
        );
        assert_eq!(roundtrip(unset).user_commands()[0].when(), None);
    }

    /// 振り分けを書いていない旧 config は「振り分けなし」（#1384 以前と同じ挙動）。
    #[test]
    fn viewer_rules_default_to_none_without_the_section() {
        assert!(AppConfig::default().viewer_rules().is_empty());

        let only_command = AppConfig {
            viewer: Some(ViewerConfig {
                command: Some("v.exe".to_string()),
                rules: None,
            }),
            ..Default::default()
        };
        assert!(only_command.viewer_rules().is_empty());
        assert_eq!(only_command.viewer_command(), Some("v.exe"));
    }

    /// 振り分けは TOML を往復しても並び（＝評価順）と値が変わらない（#1384）。
    #[test]
    fn viewer_rules_survive_a_toml_roundtrip_in_order() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: Some("fallback.exe".to_string()),
                rules: Some(vec![
                    LaunchRuleConfig {
                        patterns: Some("*.log;*.txt".to_string()),
                        command: Some(r#""C:\tools\tail.exe" -f"#.to_string()),
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: Some("*.bin".to_string()),
                        command: Some("hex.exe".to_string()),
                        commands: None,
                    },
                ]),
            }),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).expect("AppConfig を TOML へ書き出せること");
        assert!(toml_str.contains("[[viewer.rules]]"), "{toml_str}");

        let parsed = roundtrip(config.clone());
        assert_eq!(parsed.viewer, config.viewer);
        let rules = parsed.viewer_rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].patterns(), Some("*.log;*.txt"));
        assert_eq!(rules[0].command(), Some(r#""C:\tools\tail.exe" -f"#));
        assert_eq!(rules[1].patterns(), Some("*.bin"));
    }

    /// パターンか前置きを欠く行は `viewer_rules()` が落とす（config には残す）。
    ///
    /// 設定ダイアログは打ちかけの登録もそのまま保存できるので、落とす判定はここ 1 か所。
    /// 逆に config から消してしまうと「保存したのに開き直したら無くなった」になる。
    #[test]
    fn viewer_rules_drop_incomplete_entries_without_deleting_them() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: None,
                rules: Some(vec![
                    LaunchRuleConfig {
                        patterns: Some("  ".to_string()),
                        command: Some("v.exe".to_string()),
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: Some("*.log".to_string()),
                        command: Some("  ".to_string()),
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: None,
                        command: None,
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: Some("  *.bin  ".to_string()),
                        command: Some("  hex.exe  ".to_string()),
                        commands: None,
                    },
                ]),
            }),
            ..Default::default()
        };

        let rules = config.viewer_rules();
        assert_eq!(rules.len(), 1, "使えるのは 4 行目だけ");
        assert_eq!(rules[0].patterns(), Some("*.bin"), "前後の空白は落とす");
        assert_eq!(rules[0].command(), Some("hex.exe"));
        assert_eq!(
            config
                .viewer
                .as_ref()
                .unwrap()
                .rules
                .as_ref()
                .unwrap()
                .len(),
            4,
            "落とすのは読み出しだけで、config からは消さない"
        );
    }

    /// `[editor]` セクションごと無い旧 config は「明示指定なし・カーソル行 1 件」（#1490）。
    ///
    /// **これが本 Issue の既定の受け入れ条件**——設定を触っていない環境の挙動は
    /// #1886 までと同じでなければならない。
    #[test]
    fn editor_settings_default_to_the_pre_1490_behavior() {
        let config = AppConfig::default();
        assert_eq!(config.editor_command(), None);
        assert_eq!(config.editor_multiple(), EditorMultiple::Focused);
        assert_eq!(
            config.editor_confirm_threshold(),
            DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize
        );
    }

    /// 明示指定は空白のみを未指定へ畳む（`viewer_command` と同じ規約、#1490）。
    ///
    /// 設定ダイアログは入力欄を空にした結果を `Some("")` として保存する（キーごと消すと
    /// 旧値が残るため）ので、ここで畳まないと「指定を消したのに `E` がまだそのアプリで開く」
    /// になる。間の空白は引数の区切りなので落とさない。
    #[test]
    fn editor_command_folds_blank_values_to_unset() {
        // (説明, 保存されている値, 解決結果)
        let cases: [(&str, Option<&str>, Option<&str>); 5] = [
            ("キーごと無い", None, None),
            ("空欄", Some(""), None),
            ("空白のみ", Some("   "), None),
            ("前後の空白は落とす", Some("  code.exe  "), Some("code.exe")),
            (
                "間の空白は引数の区切りなので残す",
                Some(r#""C:\app\code.exe" -n"#),
                Some(r#""C:\app\code.exe" -n"#),
            ),
        ];

        for (desc, stored, expected) in cases {
            let config = AppConfig {
                editor: Some(EditorConfig {
                    command: stored.map(str::to_string),
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(config.editor_command(), expected, "{desc}");
            assert_eq!(
                roundtrip(config).editor_command(),
                expected,
                "{desc}（TOML 往復後）"
            );
        }
    }

    #[test]
    fn diff_command_blank_is_none() {
        let cases: [(Option<&str>, Option<&str>); 4] = [
            (None, None),
            (Some(""), None),
            (Some("   "), None),
            (Some("  wm.exe /u  "), Some("wm.exe /u")),
        ];
        for (stored, expected) in cases {
            let config = AppConfig {
                diff: Some(DiffConfig {
                    command: stored.map(str::to_string),
                }),
                ..Default::default()
            };
            assert_eq!(config.diff_command(), expected, "{stored:?}");
        }
        assert_eq!(AppConfig::default().diff_command(), None);
    }

    #[test]
    fn diff_config_roundtrip() {
        let command = r#""C:\Program Files\WinMerge\WinMergeU.exe" /u /e"#;
        let config = AppConfig {
            diff: Some(DiffConfig {
                command: Some(command.to_string()),
            }),
            ..Default::default()
        };
        assert_eq!(roundtrip(config).diff_command(), Some(command));
    }

    #[test]
    fn diff_absent_is_not_serialized() {
        let toml_str = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!toml_str.contains("[diff]"), "{toml_str}");
    }

    /// 複数選択の動作は既知の 3 値だけを受け、未知の値は既定へ倒す（#1490）。
    ///
    /// 未知の値で `AppConfig` 全体のデシリアライズを落とさないため、config 側は
    /// `Option<String>` のままにしてある。倒し先が既定＝現状維持なのが要点で、
    /// 綴りを間違えた config が**別の動作**になってはいけない。
    #[test]
    fn editor_multiple_accepts_the_three_known_values_and_falls_back() {
        // (保存されている値, 解決結果)
        let cases: [(Option<&str>, EditorMultiple); 7] = [
            (None, EditorMultiple::Focused),
            (Some("focused"), EditorMultiple::Focused),
            (Some("together"), EditorMultiple::Together),
            (Some("separate"), EditorMultiple::Separate),
            (Some("  together  "), EditorMultiple::Together),
            (Some(""), EditorMultiple::Focused),
            (Some("parallel"), EditorMultiple::Focused),
        ];

        for (stored, expected) in cases {
            let config = AppConfig {
                editor: Some(EditorConfig {
                    multiple: stored.map(str::to_string),
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(config.editor_multiple(), expected, "{stored:?}");
            assert_eq!(
                roundtrip(config).editor_multiple(),
                expected,
                "{stored:?}（TOML 往復後）"
            );
        }
    }

    /// 確認閾値は**読み出し側でも**クランプする（#1490）。
    ///
    /// 設定パネルの書き出し側にも同じクランプがあるが、**あちらは別の関数**で、手で書いた
    /// `config.toml` は通らない。ここを外すと `confirm_threshold = -1` が
    /// `(-1i64) as usize` で桁あふれし、**関門が一度も発火しない**まま静かに壊れる。
    #[test]
    fn editor_confirm_threshold_is_clamped_on_read() {
        // (説明, 保存されている値, 解決結果)
        let cases: [(&str, Option<i64>, usize); 5] = [
            (
                "未設定は既定",
                None,
                DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize,
            ),
            ("0 は確認しない", Some(0), 0),
            ("そのまま通る", Some(25), 25),
            ("負値は 0 へ（桁あふれさせない）", Some(-1), 0),
            (
                "桁違いは上限で頭打ち",
                Some(MAX_LAUNCH_CONFIRM_THRESHOLD + 1),
                MAX_LAUNCH_CONFIRM_THRESHOLD as usize,
            ),
        ];

        for (desc, stored, expected) in cases {
            let config = AppConfig {
                editor: Some(EditorConfig {
                    confirm_threshold: stored,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(config.editor_confirm_threshold(), expected, "{desc}");
        }
    }

    /// ユーザーコマンドの確認閾値も読み出し側でクランプする（#1345）。
    ///
    /// `[editor]` と同じ定数を共有していても**アクセサは別**なので、片方のクランプを外しても
    /// もう片方のテストは緑のままである。同じ表をこちらでも通す。
    #[test]
    fn user_command_confirm_threshold_is_clamped_on_read() {
        // (説明, 保存されている値, 解決結果)
        let cases: [(&str, Option<i64>, usize); 5] = [
            (
                "未設定は既定",
                None,
                DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize,
            ),
            ("0 は確認しない", Some(0), 0),
            ("そのまま通る", Some(25), 25),
            ("負値は 0 へ（桁あふれさせない）", Some(-1), 0),
            (
                "桁違いは上限で頭打ち",
                Some(MAX_LAUNCH_CONFIRM_THRESHOLD + 1),
                MAX_LAUNCH_CONFIRM_THRESHOLD as usize,
            ),
        ];

        for (desc, stored, expected) in cases {
            let config = AppConfig {
                user_command: Some(UserCommandOptionsConfig {
                    confirm_threshold: stored,
                }),
                ..Default::default()
            };
            assert_eq!(config.user_command_confirm_threshold(), expected, "{desc}");
            assert_eq!(
                roundtrip(config).user_command_confirm_threshold(),
                expected,
                "{desc}（TOML 往復後）"
            );
        }

        // セクションごと無い旧 config も既定として読める。
        assert_eq!(
            AppConfig::default().user_command_confirm_threshold(),
            DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize
        );
    }

    /// `per_item` は未設定・`false` が「1 回だけ起動」で、TOML 往復でも変わらない（#1345）。
    ///
    /// 既定が**書かれていない状態と同じ**であることの番人。ここが真へ倒れると、設定を
    /// 触っていない環境の登録が黙って N プロセスを起こすようになる。
    #[test]
    fn per_item_defaults_to_a_single_launch_and_survives_a_roundtrip() {
        // (保存されている値, 解決結果)
        let cases = [(None, false), (Some(false), false), (Some(true), true)];

        for (stored, expected) in cases {
            let config = AppConfig {
                user_commands: Some(vec![UserCommandConfig {
                    name: Some("ツール".to_string()),
                    program: Some("tool.exe".to_string()),
                    per_item: stored,
                    ..Default::default()
                }]),
                ..Default::default()
            };
            let read = |config: &AppConfig| config.user_commands()[0].per_item();
            assert_eq!(read(&config), expected, "{stored:?}");
            assert_eq!(
                read(&roundtrip(config)),
                expected,
                "{stored:?}（TOML 往復後）"
            );
        }
    }

    /// 内蔵コマンドの列（#1536）だけを持つ登録は実行できる。実行ファイルと列の**両方**を
    /// 持つ登録は、どちらを動かすかを決められないので実行できない（ランチャーから落ちる）。
    #[test]
    fn steps_entry_is_runnable_without_program() {
        let entry = |program: Option<&str>, steps: Option<&[&str]>| UserCommandConfig {
            name: Some("まとめて".to_string()),
            program: program.map(str::to_string),
            steps: steps.map(|s| s.iter().map(|step| step.to_string()).collect()),
            ..Default::default()
        };
        type Case<'a> = (Option<&'a str>, Option<&'a [&'a str]>, bool, &'a str);
        let cases: [Case; 6] = [
            (None, Some(&["select-all"]), true, "列だけ"),
            (Some("tool.exe"), None, true, "実行ファイルだけ（従来）"),
            (Some("tool.exe"), Some(&["select-all"]), false, "両方"),
            (None, None, false, "どちらも無い"),
            (None, Some(&[]), false, "空の列"),
            (None, Some(&["  ", ""]), false, "空欄だけの列"),
        ];
        for (program, steps, expected, desc) in cases {
            assert_eq!(entry(program, steps).is_runnable(), expected, "{desc}");
        }
    }

    /// `steps`（#1536）は前後の空白と空欄の要素を落として読み、TOML 往復で保持し、
    /// 未設定なら出力にキー自体が出ない。
    #[test]
    fn user_command_steps_round_trip_and_are_omitted_when_unset() {
        let config = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("まとめて".to_string()),
                steps: Some(vec![
                    " select-all ".to_string(),
                    String::new(),
                    "clipboard-copy".to_string(),
                ]),
                ..Default::default()
            }]),
            ..Default::default()
        };
        assert_eq!(
            roundtrip(config).user_commands()[0].steps(),
            vec!["select-all", "clipboard-copy"]
        );

        let unset = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("ツール".to_string()),
                program: Some("tool.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let text = toml::to_string(&unset).expect("serialize");
        assert!(
            !text.contains("steps"),
            "未設定の steps を書き出した: {text}"
        );
    }

    /// 自然順ソートはオプトアウト（#1357）。セクションごと無い旧 config でも有効として扱い、
    /// `false` を明示したときだけ素の辞書順へ戻す。
    #[test]
    fn test_natural_sort_enabled_defaults_to_true() {
        assert!(AppConfig::default().natural_sort_enabled());

        let config = AppConfig {
            sort: Some(SortConfig {
                natural: Some(false),
            }),
            ..Default::default()
        };
        assert!(!config.natural_sort_enabled());
        // TOML 往復で設定が保たれる（OFF が保存されずに ON へ戻らない）。
        assert!(!roundtrip(config).natural_sort_enabled());
    }

    /// Everything の索引利用はオプトアウト（#651）。セクションごと無い旧 config でも有効
    /// として扱い、`false` を明示したときだけ走査のみへ戻る。
    #[test]
    fn everything_search_is_on_by_default_and_roundtrips() {
        assert!(AppConfig::default().everything_search_enabled());

        let disabled: AppConfig = toml::from_str("[search]\neverything = false").unwrap();
        assert!(!disabled.everything_search_enabled());

        let enabled: AppConfig = toml::from_str("[search]\neverything = true").unwrap();
        assert!(enabled.everything_search_enabled());

        // TOML 往復で設定が保たれる（OFF が保存されずに ON へ戻らない）。
        assert!(!roundtrip(disabled).everything_search_enabled());
    }

    /// 常時オートフィットはオプトイン（#1829）。セクションごと無い旧 config は従来どおり
    /// （保存済みの列幅で開く）。
    #[test]
    fn test_auto_fit_columns_defaults_to_false() {
        // 既定は accessor 越しに見る。`DEFAULT_AUTO_FIT_COLUMNS` を直に assert すると定数の
        // 評価になるだけで（clippy の `assertions_on_constants`）、解決の経路を 1 本も通らない。
        assert!(!AppConfig::default().auto_fit_columns_enabled());

        let config = AppConfig {
            columns: Some(ColumnsConfig {
                auto_fit: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(config.auto_fit_columns_enabled());
        // TOML 往復で設定が保たれる（ON が保存されずに既定へ戻らない）。
        assert!(roundtrip(config).auto_fit_columns_enabled());
    }

    /// 列の自動非表示は既定で有効（#1422）。セクションごと無い旧 config でも有効、明示の
    /// false だけが無効にし、TOML 往復で保たれる。
    #[test]
    fn test_auto_hide_columns_defaults_to_true() {
        assert!(AppConfig::default().auto_hide_columns_enabled());

        let disabled = AppConfig {
            columns: Some(ColumnsConfig {
                auto_hide: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!disabled.auto_hide_columns_enabled());
        // TOML 往復で設定が保たれる（false が保存されずに既定の true へ戻らない）。
        assert!(!roundtrip(disabled).auto_hide_columns_enabled());
    }

    /// プレビューのファイル送りが隣のフォルダーへ続けて閲覧するのはオプトイン（#1408）。
    /// セクションごと無い旧 config は従来どおり（フォルダーの端で止まる）。
    #[test]
    fn test_preview_advance_across_folders_defaults_to_false() {
        assert!(!AppConfig::default().preview_advance_across_folders());

        // `[preview]` セクションを持たない旧 config でも false のまま（#1289 の規約）。
        let legacy: AppConfig = toml::from_str("version = 1").expect("最小の config を読めない");
        assert!(!legacy.preview_advance_across_folders());
    }

    /// TOML 往復で ON/OFF どちらも保たれる（#1408）。`false` を明示した場合にキーが落ちて
    /// 旧 `true` が生き残る、を防ぐ（#1429 以降と同じ形）。
    #[test]
    fn test_preview_advance_across_folders_survives_a_roundtrip() {
        let enabled = AppConfig {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(roundtrip(enabled).preview_advance_across_folders());

        let disabled = AppConfig {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        let back = roundtrip(disabled)
            .preview
            .and_then(|c| c.advance_across_folders);
        assert_eq!(back, Some(false), "false を明示したキーが落ちないこと");
    }

    /// スライドショーの間隔（#2015）は未設定なら既定 5 秒。`[preview]` セクション自体が
    /// 無い旧 config でも同じ（#1289 の規約）。
    #[test]
    fn preview_slideshow_interval_defaults_to_five_seconds() {
        assert_eq!(
            AppConfig::default().preview_slideshow_interval_secs(),
            DEFAULT_SLIDESHOW_INTERVAL_SECS as u32
        );

        let legacy: AppConfig = toml::from_str("version = 1").expect("最小の config を読めない");
        assert_eq!(
            legacy.preview_slideshow_interval_secs(),
            DEFAULT_SLIDESHOW_INTERVAL_SECS as u32
        );
    }

    /// 範囲外の値は読み出し時に [`MIN_SLIDESHOW_INTERVAL_SECS`]〜[`MAX_SLIDESHOW_INTERVAL_SECS`]
    /// へクランプする（`inactive_opacity` と同じ形）。
    #[test]
    fn preview_slideshow_interval_is_clamped_into_range() {
        let zero = AppConfig {
            preview: Some(PreviewConfig {
                slideshow_interval_secs: Some(0),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(zero.preview_slideshow_interval_secs(), 1);

        let negative = AppConfig {
            preview: Some(PreviewConfig {
                slideshow_interval_secs: Some(-3),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(negative.preview_slideshow_interval_secs(), 1);

        let too_large = AppConfig {
            preview: Some(PreviewConfig {
                slideshow_interval_secs: Some(100_000),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(too_large.preview_slideshow_interval_secs(), 3600);
    }

    /// TOML 往復で明示的な値が保たれる（#2015）。
    #[test]
    fn preview_slideshow_interval_survives_a_roundtrip() {
        let config = AppConfig {
            preview: Some(PreviewConfig {
                slideshow_interval_secs: Some(12),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(roundtrip(config).preview_slideshow_interval_secs(), 12);
    }

    /// プレビューの除外パターン（#1471）は TOML 往復で順序ごと保たれる。UNC の `\\` が
    /// エスケープの往復で崩れると、ネットワーク全体を外したつもりで外れない。
    #[test]
    fn preview_excludes_survive_a_roundtrip() {
        let patterns = vec![r"\\*".to_string(), "*.pdf".to_string()];
        let config = AppConfig {
            preview: Some(PreviewConfig {
                excludes: Some(patterns.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let back = roundtrip(config).preview.and_then(|c| c.excludes);
        assert_eq!(back, Some(patterns));
    }

    /// `[columns]` は他のキーを 1 つも書いていない config からでも読める（#1289 の規約）。
    /// セクション単位の `#[serde(default)]` が落ちると、このファイルは丸ごと捨てられて
    /// 「書いた設定が全部効かない」になる。
    #[test]
    fn auto_fit_survives_a_config_file_with_nothing_else() {
        let toml_str = "\
[columns]
auto_fit = true
";
        let config: AppConfig = toml::from_str(toml_str).expect("最小の config を読めない");
        assert!(config.auto_fit_columns_enabled());
    }

    /// カーソル移動の 3 トグル（#1482）は既定オフで、TOML 往復で保たれる。
    #[test]
    fn test_cursor_nav_toggles_default_false_and_roundtrip() {
        let d = AppConfig::default();
        assert!(!d.wrap_cursor());
        assert!(!d.side_arrow_goes_up());
        assert!(!d.root_backspace_opens_drives());

        let config = AppConfig {
            navigation: Some(NavigationConfig {
                wrap_cursor: Some(true),
                side_arrow_go_up: Some(true),
                root_backspace_drives: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        assert!(loaded.wrap_cursor());
        assert!(loaded.side_arrow_goes_up());
        assert!(loaded.root_backspace_opens_drives());
    }

    /// 即時フィルター中の「上へ」でまずフィルターを解除するのはオプトイン（#1442）。
    /// セクションごと無い旧 config は従来どおり（1 回で親へ移動）。
    #[test]
    fn test_filter_clear_on_go_up_defaults_to_false() {
        assert!(!AppConfig::default().filter_clear_on_go_up());

        let config = AppConfig {
            filter: Some(FilterConfig {
                clear_on_go_up: Some(true),
                hide_patterns: None,
                held_scopes_operations: None,
            }),
            ..Default::default()
        };
        assert!(config.filter_clear_on_go_up());
        // TOML 往復で設定が保たれる（ON が保存されずに既定へ戻らない）。
        assert!(roundtrip(config).filter_clear_on_go_up());
    }

    /// 全フォルダー共通の常時非表示パターン（#1457）。既定は空スライス、設定すれば TOML 往復で
    /// 保たれ、`[filter]` の他のキーと同じ生 TOML の実 load 経路でも読める。
    #[test]
    fn test_filter_hide_patterns_round_trip() {
        assert!(AppConfig::default().global_hide_patterns().is_empty());

        let config = AppConfig {
            filter: Some(FilterConfig {
                clear_on_go_up: None,
                hide_patterns: Some(vec!["desktop.ini".to_string(), "*.tmp".to_string()]),
                held_scopes_operations: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            config.global_hide_patterns(),
            &["desktop.ini".to_string(), "*.tmp".to_string()]
        );
        assert_eq!(
            roundtrip(config).global_hide_patterns(),
            &["desktop.ini".to_string(), "*.tmp".to_string()]
        );

        let loaded: AppConfig = toml::from_str("[filter]\nhide_patterns = ['Thumbs.db']\n")
            .expect("hide_patterns のみの config を読めない");
        assert_eq!(loaded.global_hide_patterns(), &["Thumbs.db".to_string()]);

        let empty_section: AppConfig =
            toml::from_str("[filter]\n").expect("空セクションでも読める");
        assert!(empty_section.global_hide_patterns().is_empty());
    }

    /// `[filter]` セクションが在ってキーだけ無い config でも、そのキーだけが既定になる
    /// （#1289 のコンテナ `#[serde(default)]` が効く）。
    #[test]
    fn test_filter_section_without_key_falls_back_to_default() {
        let loaded: AppConfig = toml::from_str("[filter]\n").expect("空セクションでも読める");
        assert!(!loaded.filter_clear_on_go_up());
    }

    #[test]
    fn test_registered_folder_display_label_with_label() {
        let mut f = RegisteredFolder::new("C:\\Projects\\foo".to_string());
        f.label = Some("プロジェクト".to_string());
        assert_eq!(f.display_label(), "プロジェクト");
    }

    #[test]
    fn test_registered_folder_display_label_no_label() {
        let f = RegisteredFolder::new("C:\\Projects\\foo".to_string());
        assert_eq!(f.display_label(), "foo");
    }

    #[test]
    fn test_registered_folder_display_label_no_label_forward_slash() {
        let f = RegisteredFolder::new("sharepoint://sites/data".to_string());
        assert_eq!(f.display_label(), "data");
    }

    #[test]
    fn test_registered_folder_display_label_decodes_percent_encoding() {
        let f =
            RegisteredFolder::new("https://tenant.sharepoint.com/Shared%20Documents".to_string());
        assert_eq!(f.display_label(), "Shared Documents");
    }

    #[test]
    fn test_registered_folder_display_label_decodes_site_library() {
        let f = RegisteredFolder::new(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
        );
        assert_eq!(f.display_label(), "Shared Documents");
    }

    #[test]
    fn test_registered_folder_display_label_local_path_not_decoded() {
        // ローカルパスのパーセント記号は変換しない（実在ディレクトリ名を変えない）
        let f = RegisteredFolder::new("C:\\Projects\\foo%20bar".to_string());
        assert_eq!(f.display_label(), "foo%20bar");
    }

    #[test]
    fn test_registered_folder_alias_none_is_omitted_and_some_roundtrips() {
        // None のときは TOML にキーを出さない（既存の設定ファイルの見た目を変えない）。
        let plain = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new("C:\\p".to_string())]),
            ..AppConfig::default()
        };
        let text = toml::to_string(&plain).expect("シリアライズできる");
        assert!(!text.contains("alias"), "{text}");

        let mut aliased = RegisteredFolder::new("C:\\p".to_string());
        aliased.alias = Some("仕事".to_string());
        let config = AppConfig {
            registered_folders: Some(vec![aliased]),
            ..AppConfig::default()
        };
        let text = toml::to_string(&config).expect("シリアライズできる");
        assert!(text.contains("alias"), "{text}");
        let loaded: AppConfig = toml::from_str(&text).expect("読み戻せる");
        let folders = loaded.registered_folders.expect("登録フォルダーが残る");
        assert_eq!(folders[0].alias.as_deref(), Some("仕事"));
    }

    #[test]
    fn test_onedrive_config_default() {
        let config = OneDriveConfig::default();
        assert_eq!(config.client_id, None);
        assert_eq!(config.tenant_id, None);
    }

    #[test]
    fn test_app_config_with_onedrive() {
        let config = AppConfig {
            onedrive: Some(OneDriveConfig {
                client_id: Some("test-client-id".to_string()),
                tenant_id: Some("test-tenant-id".to_string()),
                enabled: None,
            }),
            ..Default::default()
        };

        let loaded = roundtrip(config);

        let onedrive = loaded.onedrive.expect("OneDrive config should be present");
        assert_eq!(onedrive.client_id, Some("test-client-id".to_string()));
        assert_eq!(onedrive.tenant_id, Some("test-tenant-id".to_string()));
    }

    #[test]
    fn test_cloud_enabled_defaults_false_when_unset() {
        // enabled 未設定（config 構造体ごと None、または enabled = None）は
        // すべて無効扱い（既定オフ）。明示的に enabled = true を書いたサービスのみ表示する。
        let config = AppConfig::default();
        assert!(!config.sharepoint_enabled());
        assert!(!config.onedrive_enabled());
        assert!(!config.google_drive_enabled());
        assert!(!config.dropbox_enabled());
        assert!(!config.box_enabled());
        assert!(!config.pcloud_enabled());
        // `[pcloud]` 節があっても `enabled` を書かなければ無効のまま。
        let section_only = AppConfig {
            pcloud: Some(PCloudConfig::default()),
            ..Default::default()
        };
        assert!(!section_only.pcloud_enabled());
    }

    /// **設定を書いていない利用者の書き出し形式は #1874 の固定値のまま**（#1885）。
    ///
    /// セクションごと無い旧 config も、`[google_drive]` は在るが `export_*` を書いていない
    /// config も同じ既定へ倒れる。ここが動くと、更新しただけで出力の形が変わる。
    #[test]
    fn google_export_formats_default_when_unset() {
        use crate::domain::google_export::GoogleExportFormats;

        assert_eq!(
            AppConfig::default().google_export_formats(),
            GoogleExportFormats::default(),
            "セクションごと無い config"
        );
        let with_section = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                client_id: Some("id".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            with_section.google_export_formats(),
            GoogleExportFormats::default(),
            "`export_*` を書いていない config"
        );
    }

    /// **書いた綴りが種別ごとに反映され、未知の綴りだけが既定へ倒れる**（#1885）。
    ///
    /// 1 つでも綴りを間違えると全部が既定へ落ちる実装だと、直したつもりの利用者が
    /// 「他の 3 つも効かなくなった」に当たる。倒すのは間違えた種別だけ。
    #[test]
    fn google_export_formats_read_each_kind_and_fall_back_per_kind() {
        use crate::domain::google_export::{
            DocumentFormat, DrawingFormat, PresentationFormat, SpreadsheetFormat,
        };

        let config = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                export_document: Some("pdf".to_string()),
                export_spreadsheet: Some("csv".to_string()),
                // 他の種別でしか選べない綴り＝この種別では未知。ここだけ既定へ倒れる。
                export_presentation: Some("epub".to_string()),
                export_drawing: Some("SVG".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let formats = config.google_export_formats();
        assert_eq!(formats.document, DocumentFormat::Pdf);
        assert_eq!(formats.spreadsheet, SpreadsheetFormat::Csv);
        assert_eq!(
            formats.presentation,
            PresentationFormat::Pptx,
            "未知の綴りはその種別だけが既定へ倒れること"
        );
        assert_eq!(formats.drawing, DrawingFormat::Svg, "大小は区別しない");
    }

    /// `export_*` が toml を往復する（#1885）。書き出せていなければ、設定ダイアログで選んでも
    /// 次の起動で既定へ戻る。
    #[test]
    fn google_export_formats_survive_a_toml_roundtrip() {
        use crate::domain::google_export::DocumentFormat;

        let config = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                export_document: Some("md".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            roundtrip(config).google_export_formats().document,
            DocumentFormat::Md
        );
    }

    #[test]
    fn test_cloud_enabled_reflects_explicit_value() {
        let config = AppConfig {
            sharepoint: Some(SharePointConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            dropbox: Some(DropboxConfig {
                client_id: None,
                enabled: Some(false),
            }),
            ..Default::default()
        };
        // 明示 true は有効、明示 false は無効。
        assert!(config.sharepoint_enabled());
        assert!(!config.dropbox_enabled());
        // enabled を持たないサービスは無効扱い（既定オフ）。
        assert!(!config.onedrive_enabled());
    }

    #[test]
    fn test_cloud_enabled_roundtrip() {
        // enabled = Some(true) が toml 往復で保持されることを確認。
        let config = AppConfig {
            box_storage: Some(BoxConfig {
                client_id: Some("box-client".to_string()),
                client_secret: None,
                enabled: Some(true),
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        assert!(loaded.box_enabled());
    }

    /// `[pcloud] enabled = true` は toml 往復で残り、`false` / 未設定は無効のまま。
    #[test]
    fn test_pcloud_enabled_roundtrip() {
        let config = AppConfig {
            pcloud: Some(PCloudConfig {
                enabled: Some(true),
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(
            toml_str.contains("[pcloud]"),
            "toml セクションは [pcloud] であるべき: {toml_str}"
        );
        assert!(roundtrip(config).pcloud_enabled());

        let parsed: AppConfig = toml::from_str("[pcloud]\nenabled = false\n").expect("parse");
        assert!(!parsed.pcloud_enabled());
        let parsed: AppConfig = toml::from_str("[pcloud]\nenabled = true\n").expect("parse");
        assert!(parsed.pcloud_enabled());
    }

    #[test]
    fn test_box_config_toml_roundtrip_uses_box_section() {
        // `box` は Rust の予約語のためフィールド名は box_storage だが、
        // serde rename により toml セクションは [box] になることを確認する。
        let config = AppConfig {
            box_storage: Some(BoxConfig {
                client_id: Some("box-client".to_string()),
                client_secret: None,
                enabled: None,
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(
            toml_str.contains("[box]"),
            "toml セクションは [box] であるべき: {toml_str}"
        );
        let loaded = roundtrip(config);
        let box_cfg = loaded.box_storage.expect("box config should be present");
        assert_eq!(box_cfg.client_id, Some("box-client".to_string()));
    }

    #[test]
    fn test_box_config_client_secret_not_serialized() {
        // client_secret は DPAPI 保護のため toml へ書き出さない（skip_serializing）。
        let config = AppConfig {
            box_storage: Some(BoxConfig {
                client_id: Some("box-client".to_string()),
                client_secret: Some("should-not-appear".to_string()),
                enabled: None,
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(!toml_str.contains("should-not-appear"));
        assert!(!toml_str.contains("client_secret"));
    }

    /// #1359: `cascade` は欠落で false、true は往復で残り、false は保存で省略される。
    #[test]
    fn registered_folder_cascade_roundtrips_and_defaults_false() {
        let loaded: AppConfig = toml::from_str(
            "registered_folders = [\n  { path = 'C:\\a' },\n  { path = 'C:\\b', cascade = true },\n  { path = 'C:\\c', cascade = false },\n]\n",
        )
        .expect("deserialize");
        let folders = loaded.registered_folders.clone().expect("folders");
        assert_eq!(folders.len(), 3);
        assert!(!folders[0].cascade, "cascade 欠落は false");
        assert!(folders[1].cascade, "cascade = true は true");
        assert!(!folders[2].cascade);

        let serialized = toml::to_string(&loaded).expect("serialize");
        assert_eq!(
            serialized.matches("cascade").count(),
            1,
            "true のエントリだけ cascade を書く: {serialized}"
        );
        assert!(serialized.contains("cascade = true"));
        let again = roundtrip(loaded);
        let folders = again.registered_folders.expect("folders");
        assert!(!folders[0].cascade && folders[1].cascade && !folders[2].cascade);
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_sharepoint() {
        // SharePoint https:// URL が TOML で正しく往復できることを確認する
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let folder = roundtrip_single_folder(url);
        // VirtualPath として復元できることも確認
        assert_eq!(
            VirtualPath::from_string(&folder.path),
            VirtualPath::SharePoint {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_onedrive() {
        // OneDrive https:// URL が TOML で正しく往復できることを確認する
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
        let folder = roundtrip_single_folder(url);
        // VirtualPath として復元できることも確認
        assert_eq!(
            VirtualPath::from_string(&folder.path),
            VirtualPath::OneDrive {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_local() {
        // ローカルパスが TOML で正しく往復できることを確認する
        use crate::domain::virtual_path::VirtualPath;
        let path = "C:\\Users\\foo\\Documents";
        let folder = roundtrip_single_folder(path);
        assert_eq!(
            VirtualPath::from_string(&folder.path),
            VirtualPath::Physical(std::path::PathBuf::from(path))
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_unc() {
        // UNCパス（\\server\share）が TOML で正しく往復できることを確認する
        use crate::domain::virtual_path::VirtualPath;
        let path = r"\\server\share\folder";
        let folder = roundtrip_single_folder(path);
        let vpath = VirtualPath::from_string(&folder.path);
        assert!(vpath.is_smb(), "UNC path should be recognized as SMB");
    }

    #[test]
    fn test_file_colors_defaults_when_section_absent() {
        // #865: セクションごと無い旧 config は「内蔵パレットで色分け・隠しは淡色」。
        let config = AppConfig::default();
        assert!(config.file_colors_enabled());
        assert!(config.dim_hidden_files());
        assert!(config.file_color_overrides(false).is_empty());
        assert!(config.file_color_overrides(true).is_empty());
    }

    #[test]
    fn test_file_colors_toml_roundtrip() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                dim_hidden: Some(true),
                light: Some(BTreeMap::from([(
                    "executable".to_string(),
                    "#B3261E".to_string(),
                )])),
                dark: Some(BTreeMap::from([(
                    "archive".to_string(),
                    "#D9A6F2".to_string(),
                )])),
                warn_suspicious_names: Some(false),
                suspicious_light: Some("#A3006E".to_string()),
                suspicious_dark: Some("#FF8AC8".to_string()),
                age_colors: Some(true),
                age_light: Some(BTreeMap::from([("day".to_string(), "#C43E00".to_string())])),
                age_dark: Some(BTreeMap::from([(
                    "older".to_string(),
                    "#A8B0BE".to_string(),
                )])),
                attribute_colors: Some(true),
                attribute_rules: Some(vec![AttributeRuleConfig {
                    attr: Some("readonly".to_string()),
                    light: Some("#467800".to_string()),
                    dark: None,
                }]),
                created_age_colors: Some(true),
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[file_colors]"), "{toml_str}");
        assert!(toml_str.contains("[file_colors.light]"), "{toml_str}");
        assert!(toml_str.contains("[file_colors.age_light]"), "{toml_str}");
        assert!(
            toml_str.contains("[[file_colors.attribute_rules]]"),
            "{toml_str}"
        );
        let parsed: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed.file_colors, config.file_colors);
        assert!(!parsed.file_colors_enabled());
        assert!(parsed.dim_hidden_files());
        assert_eq!(
            parsed
                .file_color_overrides(true)
                .get("archive")
                .map(String::as_str),
            Some("#D9A6F2")
        );
        // 逆のテーマ側は空（片方だけ書いた設定がもう片方へ漏れない）。
        assert!(parsed.file_color_overrides(false).get("archive").is_none());
        // 偽装名の警告（#1372）も同じセクションを往復する。
        assert!(!parsed.warn_suspicious_names());
        assert_eq!(parsed.suspicious_name_color(false), Some("#A3006E"));
        assert_eq!(parsed.suspicious_name_color(true), Some("#FF8AC8"));
        // 経過時間の色分け（#1416）も同じセクションを往復する。
        assert!(parsed.modified_age_colors_enabled());
        assert_eq!(
            parsed
                .modified_age_color_overrides(false)
                .get("day")
                .map(String::as_str),
            Some("#C43E00")
        );
        assert_eq!(
            parsed
                .modified_age_color_overrides(true)
                .get("older")
                .map(String::as_str),
            Some("#A8B0BE")
        );
        // ここもテーマを跨がない（ライトに書いた帯がダーク側へ漏れない）。
        assert!(
            parsed
                .modified_age_color_overrides(true)
                .get("day")
                .is_none()
        );
        // 属性の色分けと作成日時の色分け（#1438）も同じセクションを往復する。
        assert!(parsed.attribute_colors_enabled());
        assert!(parsed.created_age_colors_enabled());
        let rules = parsed
            .attribute_color_rules()
            .expect("規則が往復していない");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].attr.as_deref(), Some("readonly"));
        assert_eq!(rules[0].light.as_deref(), Some("#467800"));
        assert_eq!(rules[0].dark, None);
    }

    #[test]
    fn attribute_and_created_age_colors_are_opt_in() {
        // #1438: どちらも未設定は無効。規則は「書いていない」と「空の表を書いた」を潰さない。
        let config = AppConfig::default();
        assert!(!config.attribute_colors_enabled());
        assert!(!config.created_age_colors_enabled());
        assert!(config.attribute_color_rules().is_none());

        let empty = AppConfig {
            file_colors: Some(FileColorConfig {
                attribute_rules: Some(Vec::new()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(empty.attribute_color_rules(), Some(&[][..]));
    }

    /// #1416: 経過時間の色分けは**オプトイン**。キーが無い config でも、`[file_colors]` の
    /// 他の軸（既定オン）に引きずられて有効にならない。
    #[test]
    fn test_modified_age_colors_default_to_off() {
        assert!(!AppConfig::default().modified_age_colors_enabled());
        assert!(
            AppConfig::default()
                .modified_age_color_overrides(false)
                .is_empty()
        );
        assert!(
            AppConfig::default()
                .modified_age_color_overrides(true)
                .is_empty()
        );
        // セクションはあるがキーが無い場合も同じ（他の軸は有効のまま）。
        let config = AppConfig {
            file_colors: Some(FileColorConfig::default()),
            ..Default::default()
        };
        assert!(!config.modified_age_colors_enabled());
        assert!(config.file_colors_enabled());
    }

    /// #1372: `[file_colors]` に警告のキーが無い旧 config は「有効・内蔵既定色」として扱う。
    #[test]
    fn test_suspicious_name_warning_defaults_to_on() {
        assert!(AppConfig::default().warn_suspicious_names());
        assert_eq!(AppConfig::default().suspicious_name_color(false), None);
        assert_eq!(AppConfig::default().suspicious_name_color(true), None);
        // セクションはあるがキーが無い場合も同じ。
        let config = AppConfig {
            file_colors: Some(FileColorConfig::default()),
            ..Default::default()
        };
        assert!(config.warn_suspicious_names());
        assert_eq!(config.suspicious_name_color(false), None);
    }

    /// #1429: `[panes]` セクションごと無い旧 config は減光しない（オプトイン）。
    #[test]
    fn test_inactive_pane_dim_defaults_to_off() {
        assert_eq!(AppConfig::default().inactive_pane_dim_alpha(), 0);
        // セクションはあるがキーが無い場合も同じ（既定オフ）。
        let config = AppConfig {
            panes: Some(PaneConfig::default()),
            ..Default::default()
        };
        assert_eq!(config.inactive_pane_dim_alpha(), 0);
        // 不透明度だけ書いても、有効化しなければ減光しない。
        let config = AppConfig {
            panes: Some(PaneConfig {
                dim_inactive: None,
                inactive_opacity: Some(60),
            }),
            ..Default::default()
        };
        assert_eq!(config.inactive_pane_dim_alpha(), 0);
    }

    /// #1429: 有効時のベール不透明度は `255 * (100 - 不透明度%) / 100`。
    /// 既定（80%）は 51、100% は「減光なし」と同義の 0 になる。
    #[test]
    fn test_inactive_pane_dim_alpha_from_opacity() {
        let alpha_for = |opacity: Option<i64>| {
            AppConfig {
                panes: Some(PaneConfig {
                    dim_inactive: Some(true),
                    inactive_opacity: opacity,
                }),
                ..Default::default()
            }
            .inactive_pane_dim_alpha()
        };
        assert_eq!(alpha_for(None), 51, "既定は 80% = 51/255");
        assert_eq!(alpha_for(Some(DEFAULT_INACTIVE_PANE_OPACITY)), 51);
        assert_eq!(alpha_for(Some(100)), 0, "100% は減光なし");
        assert_eq!(alpha_for(Some(50)), 127);
        // 範囲外は下限 50% / 上限 100% へクランプする（真っ暗にはしない）。
        assert_eq!(
            alpha_for(Some(0)),
            alpha_for(Some(MIN_INACTIVE_PANE_OPACITY))
        );
        assert_eq!(
            alpha_for(Some(-5)),
            alpha_for(Some(MIN_INACTIVE_PANE_OPACITY))
        );
        assert_eq!(alpha_for(Some(1000)), 0);
    }

    /// #1429: 範囲外の不透明度を書いても、そのキーだけがクランプされて他の設定は生き残る
    /// （`AppConfig` 全体が既定へ落ちない）。
    #[test]
    fn test_inactive_opacity_out_of_range_does_not_fail_the_whole_config() {
        let toml_str = r#"
language = "ja"

[panes]
dim_inactive = true
inactive_opacity = 900
"#;
        let loaded: AppConfig = toml::from_str(toml_str).expect("deserialize");
        assert_eq!(loaded.language.as_deref(), Some("ja"));
        assert_eq!(loaded.inactive_pane_dim_alpha(), 0);
    }

    /// #1429: TOML 往復で設定が保たれる（再起動後も効く）。
    #[test]
    fn test_panes_toml_roundtrip() {
        let config = AppConfig {
            panes: Some(PaneConfig {
                dim_inactive: Some(true),
                inactive_opacity: Some(70),
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[panes]"), "{toml_str}");
        let parsed = roundtrip(config.clone());
        assert_eq!(parsed.panes, config.panes);
        assert_eq!(parsed.inactive_pane_dim_alpha(), 76);
    }

    /// #1429: 使っていないセクションは書き出さない（`file_colors` と同じ扱い）。
    #[test]
    fn test_panes_absent_section_is_not_serialized() {
        let toml_str = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!toml_str.contains("panes"), "{toml_str}");
    }

    #[test]
    fn test_file_colors_absent_section_is_not_serialized() {
        // 使っていないセクションを書き出さない（`skip_serializing_if`）。既定 config を保存
        // しただけで見覚えのないセクションが増えるのを避ける。
        let toml_str = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!toml_str.contains("file_colors"), "{toml_str}");
    }

    #[test]
    fn test_file_colors_unknown_entries_do_not_fail_the_whole_config() {
        // 未知のグループ名・壊れた色があっても `AppConfig` 全体のデシリアライズは通り、
        // 他の設定（ここでは language）が既定へ巻き戻らないこと。
        // 既定 config を土台にする（`[window]` 等の必須フィールドを手書きしないため）。
        // セクションは末尾に足す——TOML はテーブル見出し以降が同じテーブルに属するので、
        // 途中へ挟むとトップレベルのキーがそのテーブルへ吸い込まれる。
        let base = AppConfig {
            language: Some("ja".to_string()),
            ..Default::default()
        };
        // 色の `#` が閉じ記号と衝突しないよう `r##"…"##`。
        let toml_str = format!(
            "{}{}",
            toml::to_string(&base).expect("serialize"),
            r##"
[file_colors]
enabled = true

[file_colors.light]
executable = "not-a-color"
nonexistent-group = "#FFFFFF"
"##
        );
        let parsed: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed.language.as_deref(), Some("ja"));
        assert_eq!(parsed.file_color_overrides(false).len(), 2);
    }

    #[test]
    fn test_view_properties_default_is_all_none() {
        // 器の既定は全項目 None（＝すべて上位フォールバックに委ねる）。
        let vp = ViewProperties::default();
        assert_eq!(vp.view_mode, None);
        assert_eq!(vp.sort_role, None);
        assert_eq!(vp.sort_descending, None);
        assert_eq!(vp.show_hidden, None);
        assert_eq!(vp.visible_columns, None);
        assert_eq!(vp.column_widths, None);
    }

    #[test]
    fn test_folder_views_toml_shape() {
        // folder_views はパス文字列をクオートキーにしたネストテーブルになる（flatten 不使用）。
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file://C:/Users/foo/Pictures".to_string(),
                ViewProperties {
                    sort_role: Some("size".to_string()),
                    sort_descending: Some(true),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        // クオートキーのテーブル見出し。
        assert!(
            toml_str.contains("[folder_views.\"file://C:/Users/foo/Pictures\"]"),
            "folder_views はクオートキーのテーブルであるべき: {toml_str}"
        );
        assert!(toml_str.contains("sort_role = \"size\""), "{toml_str}");
        assert!(toml_str.contains("sort_descending = true"), "{toml_str}");
        // None 項目は skip_serializing_if で書き出されない。
        assert!(!toml_str.contains("view_mode"), "{toml_str}");
        assert!(!toml_str.contains("show_hidden"), "{toml_str}");
    }

    #[test]
    fn test_folder_views_roundtrip() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "file://C:/Users/foo/Pictures".to_string(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        sort_descending: Some(true),
                        ..Default::default()
                    },
                ),
                (
                    "gdrive://root".to_string(),
                    ViewProperties {
                        sort_role: Some("modified".to_string()),
                        sort_descending: Some(false),
                        column_widths: Some(BTreeMap::from([("name".to_string(), 300)])),
                        ..Default::default()
                    },
                ),
            ])),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let views = loaded.folder_views.expect("folder_views present");
        assert_eq!(views.len(), 2);
        let pics = views
            .get("file://C:/Users/foo/Pictures")
            .expect("pics entry");
        assert_eq!(pics.sort_role, Some("size".to_string()));
        assert_eq!(pics.sort_descending, Some(true));
        let gd = views.get("gdrive://root").expect("gdrive entry");
        assert_eq!(
            gd.column_widths,
            Some(BTreeMap::from([("name".to_string(), 300)]))
        );
    }

    /// 大小違いの綴りでも `location_match_key`（#2302）で同一の場所として引ける。
    #[test]
    fn folder_view_matches_other_case() {
        use crate::domain::virtual_path::VirtualPath;
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file:///C:/work/Foo".to_string(),
                ViewProperties {
                    sort_role: Some("size".to_string()),
                    sort_descending: Some(true),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(config.folder_view("file:///C:/Work/foo").is_some());
        assert_eq!(
            config.resolved_sort("file:///C:/Work/foo"),
            Some(("size".to_string(), true, Vec::new()))
        );

        let a = VirtualPath::Physical(std::path::PathBuf::from(r"\\LOCALHOST\c$\x"));
        let b = VirtualPath::Physical(std::path::PathBuf::from(r"\\localhost\C$\X"));
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                a.to_canonical_url(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(config.folder_view(&b.to_canonical_url()).is_some());
    }

    /// 大小違いの旧キーへ書くと、今の綴りの 1 件へ付け替わり中身も引き継ぐ（#2302）。
    #[test]
    fn set_folder_sort_rekeys_legacy_spelling() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file:///C:/work/Foo".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_sort(
            "file:///C:/Work/foo".to_string(),
            "size".to_string(),
            false,
            Vec::new(),
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "重複が残ってはいけない: {views:?}");
        let entry = views.get("file:///C:/Work/foo").expect("今の綴りのキー");
        assert_eq!(
            entry.view_mode,
            Some("grid".to_string()),
            "旧キーの中身を引き継ぐ"
        );
        assert_eq!(entry.sort_role, Some("size".to_string()));
        assert_eq!(entry.sort_descending, Some(false));
    }

    /// 完全一致キーがあれば、他の大小違いキーは消えるが完全一致側の中身は保持する（#2302）。
    #[test]
    fn folder_view_entry_exact_match_drops_other_variants() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "file:///C:/Work/foo".to_string(),
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        ..Default::default()
                    },
                ),
                (
                    "file:///C:/work/Foo".to_string(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            ..Default::default()
        };
        config.set_folder_sort(
            "file:///C:/Work/foo".to_string(),
            "name".to_string(),
            false,
            Vec::new(),
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "完全一致以外は消える: {views:?}");
        let entry = views.get("file:///C:/Work/foo").expect("完全一致キー");
        assert_eq!(
            entry.view_mode,
            Some("grid".to_string()),
            "完全一致側の中身を保持する"
        );
        assert_eq!(entry.sort_role, Some("name".to_string()));
    }

    /// 大小違いの複数キーがあっても `clear_folder_view` は全部消す（#2302）。
    #[test]
    fn clear_folder_view_removes_all_case_variants() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "file:///C:/work/Foo".to_string(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        ..Default::default()
                    },
                ),
                (
                    "file:///C:/Work/foo".to_string(),
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            ..Default::default()
        };
        assert!(config.clear_folder_view("file:///C:/WORK/FOO"));
        assert!(config.folder_views.is_none());
    }

    /// 大小を区別するスキームは別エントリのまま（#2302）。
    #[test]
    fn folder_view_case_sensitive_scheme_stays_distinct() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "gdrive://A".to_string(),
                ViewProperties {
                    sort_role: Some("size".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(config.folder_view("gdrive://a").is_none());
    }

    #[test]
    fn test_keybindings_toml_roundtrip_via_try_into() {
        // #41: [keybindings] は "chord = コマンド名" のフラットな文字列マップ。
        // ConfigRepository::load と同じ toml::Value::try_into 経路で取りこぼさないこと
        // （flatten 不使用の担保）を確認する。完全な config を経由して window 等の
        // 必須フィールドも満たす。
        let config = AppConfig {
            keybindings: Some(BTreeMap::from([
                cmd("F2", "rename"),
                cmd("Ctrl+Insert", "tab_new"),
                cmd("D", ""),
            ])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        let value: toml::Value = toml::from_str(&toml_str).expect("parse to Value");
        let cfg: AppConfig = value.try_into().expect("try_into AppConfig");
        let kb = cfg.keybindings.expect("keybindings present");
        assert_eq!(
            kb.get("F2"),
            Some(&KeybindingEntry::Command("rename".into()))
        );
        assert_eq!(
            kb.get("Ctrl+Insert"),
            Some(&KeybindingEntry::Command("tab_new".into()))
        );
        assert_eq!(kb.get("D"), Some(&KeybindingEntry::Command(String::new())));
    }

    /// `[keybindings]` の平らな値を `KeybindingEntry::Command` にする補助。
    fn cmd(chord: &str, name: &str) -> (String, KeybindingEntry) {
        (
            chord.to_string(),
            KeybindingEntry::Command(name.to_string()),
        )
    }

    /// #1351: 平らな値と `list` / `tree` サブテーブルの混在が `toml::to_string` → 再読込で往復する。
    /// 値がテーブルより後ろに並んでも（BTreeMap 順で `list` が `Z` より前）壊れないこと。
    #[test]
    fn keybindings_sections_roundtrip_via_toml() {
        let config = AppConfig {
            keybindings: Some(BTreeMap::from([
                cmd("F2", "rename"),
                cmd("Z", "delete"),
                (
                    "list".to_string(),
                    KeybindingEntry::Section(BTreeMap::from([
                        ("I".to_string(), "copy".to_string()),
                        ("D".to_string(), String::new()),
                    ])),
                ),
                (
                    "tree".to_string(),
                    KeybindingEntry::Section(BTreeMap::from([(
                        "K".to_string(),
                        "new_folder".to_string(),
                    )])),
                ),
            ])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[keybindings.list]"), "{toml_str}");
        assert!(toml_str.contains("[keybindings.tree]"), "{toml_str}");
        let value: toml::Value = toml::from_str(&toml_str).expect("parse to Value");
        let cfg: AppConfig = value.try_into().expect("try_into AppConfig");
        assert_eq!(cfg.keybindings, config.keybindings);
        // 文字列からの直接デシリアライズも同じ。
        let direct: AppConfig = toml::from_str(&toml_str).expect("from_str");
        assert_eq!(direct.keybindings, config.keybindings);
    }

    /// #1351: 従来の平らな `[keybindings]`（文字列だけ）は変わらず読める。
    #[test]
    fn legacy_flat_keybindings_still_deserialize() {
        let cfg: AppConfig = toml::from_str(
            "[keybindings]
F2 = \"rename\"
\"Ctrl+Insert\" = \"tab_new\"
D = \"\"
",
        )
        .expect("from_str");
        assert_eq!(
            cfg.keybindings,
            Some(BTreeMap::from([
                cmd("F2", "rename"),
                cmd("Ctrl+Insert", "tab_new"),
                cmd("D", ""),
            ]))
        );
    }

    #[test]
    fn test_keybindings_serialize_shape() {
        // Some のときは [keybindings] テーブルとして書き出される。
        let config = AppConfig {
            keybindings: Some(BTreeMap::from([cmd("F2", "rename")])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[keybindings]"), "{toml_str}");
        assert!(toml_str.contains("F2 = \"rename\""), "{toml_str}");
        // None（未設定）なら skip_serializing_if で書き出されない。
        let empty_toml = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!empty_toml.contains("keybindings"), "{empty_toml}");
    }

    /// #1380: `[incremental_search]` の toml → struct → toml 往復。未設定なら書き出されない。
    #[test]
    fn test_incremental_search_config_toml_roundtrip() {
        let config = AppConfig {
            incremental_search: Some(IncrementalSearchConfig {
                forward: Some("Alt".to_string()),
                backward: Some("Alt+Shift".to_string()),
                match_mode: Some("substring".to_string()),
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(toml_str.contains("[incremental_search]"), "{toml_str}");
        let value: toml::Value = toml::from_str(&toml_str).expect("parse to Value");
        let cfg: AppConfig = value.try_into().expect("try_into AppConfig");
        let isearch = cfg.incremental_search.expect("incremental_search present");
        assert_eq!(isearch.forward, Some("Alt".to_string()));
        assert_eq!(isearch.backward, Some("Alt+Shift".to_string()));
        assert_eq!(isearch.match_mode, Some("substring".to_string()));

        // 未設定なら skip_serializing_if で書き出されない。
        let empty_toml = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!empty_toml.contains("incremental_search"), "{empty_toml}");
    }

    #[test]
    fn test_keyboard_layout_roundtrip_and_unknown_falls_back_to_jis() {
        // #1529: 判定結果は文字列で保存され、読み戻して同じ配列になる。
        for layout in [KeyboardLayout::Jis, KeyboardLayout::Us] {
            let config = AppConfig {
                keyboard_layout: Some(layout.as_config_value().to_string()),
                ..Default::default()
            };
            let toml_str = toml::to_string(&config).expect("serialize");
            let back: AppConfig = toml::from_str(&toml_str).expect("deserialize");
            assert_eq!(
                KeyboardLayout::from_config_value(back.keyboard_layout.as_deref()),
                layout,
                "{toml_str}"
            );
        }
        // 未記載は None（＝初回判定の対象）で、書き出しもしない。
        let empty: AppConfig = toml::from_str("").expect("deserialize");
        assert_eq!(empty.keyboard_layout, None);
        let empty_toml = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!empty_toml.contains("keyboard_layout"), "{empty_toml}");
        // 大小は無視し、未知の値は設定全体を落とさず JIS 扱い。
        assert_eq!(
            KeyboardLayout::from_config_value(Some(" US ")),
            KeyboardLayout::Us
        );
        let typo: AppConfig = toml::from_str("keyboard_layout = \"usa\"").expect("deserialize");
        assert_eq!(
            KeyboardLayout::from_config_value(typo.keyboard_layout.as_deref()),
            KeyboardLayout::Jis
        );
    }

    #[test]
    fn test_resolved_sort_prefers_folder_over_defaults() {
        // フォルダー個別があればグローバル既定より優先される。
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                sort_role: Some("name".to_string()),
                sort_descending: Some(false),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("size".to_string()),
                    sort_descending: Some(true),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_sort("C:\\pics"),
            Some(("size".to_string(), true, Vec::new()))
        );
    }

    #[test]
    fn test_resolved_sort_falls_back_to_defaults() {
        // フォルダー個別が無いパスはグローバル既定へフォールバック。
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                sort_role: Some("modified".to_string()),
                sort_descending: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_sort("C:\\other"),
            Some(("modified".to_string(), true, Vec::new()))
        );
    }

    #[test]
    fn test_resolved_sort_none_when_unset() {
        // フォルダー個別もグローバル既定も無ければ None（呼び出し側でハードコード既定）。
        let config = AppConfig::default();
        assert_eq!(config.resolved_sort("C:\\any"), None);
    }

    #[test]
    fn test_resolved_sort_descending_defaults_false_when_role_only() {
        // role のみ保存された古いエントリでは descending は昇順（false）扱い。
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("type".to_string()),
                    sort_descending: None,
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_sort("C:\\pics"),
            Some(("type".to_string(), false, Vec::new()))
        );
    }

    /// `sort_then`（#1462）が TOML へ配列として書かれ、読み戻して一致する。
    #[test]
    fn sort_then_roundtrips_in_toml() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("type".to_string()),
                    sort_then: Some(vec!["modified:desc".to_string(), "size:asc".to_string()]),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(
            toml_str.contains("sort_then = [\"modified:desc\", \"size:asc\"]"),
            "{toml_str}"
        );
        let parsed: AppConfig = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed.folder_views, config.folder_views);
    }

    /// 副キーを空で保存すると `sort_then` キーは書かれず、前に保存した副キーも消える。
    #[test]
    fn set_folder_sort_with_empty_secondaries_writes_no_sort_then_key() {
        let mut config = AppConfig::default();
        config.set_folder_sort(
            "C:\\pics".to_string(),
            "size".to_string(),
            true,
            vec!["name:asc".to_string()],
        );
        assert!(toml::to_string(&config).unwrap().contains("sort_then"));
        config.set_folder_sort("C:\\pics".to_string(), "size".to_string(), true, Vec::new());
        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(!toml_str.contains("sort_then"), "{toml_str}");
        assert_eq!(
            config.resolved_sort("C:\\pics"),
            Some(("size".to_string(), true, Vec::new()))
        );
    }

    /// 副キーは `sort_role` を取った階層と組で取る（フォルダーに `sort_role` だけがあれば、
    /// 既定側の `sort_then` は混ざらない）。フォルダーに何も無ければ既定の組をそのまま使う。
    #[test]
    fn resolved_sort_secondaries_follow_role_source() {
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                sort_role: Some("name".to_string()),
                sort_then: Some(vec!["size:desc".to_string()]),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("type".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_sort("C:\\pics"),
            Some(("type".to_string(), false, Vec::new())),
            "フォルダー個別の sort_role には既定側の sort_then を付けない"
        );
        assert_eq!(
            config.resolved_sort("C:\\other"),
            Some(("name".to_string(), false, vec!["size:desc".to_string()])),
            "フォルダーに無ければ既定の role と sort_then を組で取る"
        );
    }

    /// サブツリー一括適用のスナップショット（`resolved_view_properties`）が副キーも運ぶ。
    #[test]
    fn resolved_view_properties_carries_sort_then() {
        let mut config = AppConfig::default();
        config.set_folder_sort(
            "C:\\pics".to_string(),
            "type".to_string(),
            false,
            vec!["modified:desc".to_string()],
        );
        assert_eq!(
            config.resolved_view_properties("C:\\pics").sort_then,
            Some(vec!["modified:desc".to_string()])
        );
        config.set_folder_sort(
            "C:\\pics".to_string(),
            "type".to_string(),
            false,
            Vec::new(),
        );
        assert_eq!(config.resolved_view_properties("C:\\pics").sort_then, None);
    }

    #[test]
    fn test_set_folder_sort_inserts_new_entry() {
        let mut config = AppConfig::default();
        config.set_folder_sort("C:\\pics".to_string(), "size".to_string(), true, Vec::new());
        let views = config.folder_views.as_ref().expect("inserted");
        assert_eq!(views.len(), 1);
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(entry.sort_role, Some("size".to_string()));
        assert_eq!(entry.sort_descending, Some(true));
    }

    #[test]
    fn test_resolved_view_mode_folder_over_defaults() {
        // フォルダー個別がグローバル既定より優先される（#535）。
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                view_mode: Some("details".to_string()),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_view_mode("C:\\pics"),
            Some("grid".to_string())
        );
        // 個別が無いパスはグローバル既定へフォールバック。
        assert_eq!(
            config.resolved_view_mode("C:\\other"),
            Some("details".to_string())
        );
    }

    #[test]
    fn test_resolved_view_mode_none_when_unset() {
        let config = AppConfig::default();
        assert_eq!(config.resolved_view_mode("C:\\any"), None);
    }

    #[test]
    fn test_resolved_icon_size_folder_over_defaults() {
        // アイコンサイズ段（#883）も view_mode と同じ階層フォールバック。
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                icon_size: Some("large".to_string()),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    icon_size: Some("extra-large".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_icon_size("C:\\pics"),
            Some("extra-large".to_string())
        );
        assert_eq!(
            config.resolved_icon_size("C:\\other"),
            Some("large".to_string())
        );
        assert_eq!(AppConfig::default().resolved_icon_size("C:\\any"), None);
    }

    /// アイコンサイズの保存は同じエントリの他項目（表示モード・ソート）を壊さない（#883）。
    /// ここが全置換だと、サイズを変えるたびにそのフォルダーの他の表示設定が消える。
    #[test]
    fn test_set_folder_icon_size_upsert_preserves_other_fields() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    sort_role: Some("name".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_icon_size("C:\\pics".to_string(), "large".to_string());
        let entry = config
            .folder_views
            .as_ref()
            .unwrap()
            .get("C:\\pics")
            .expect("pics entry");
        assert_eq!(entry.icon_size, Some("large".to_string()));
        assert_eq!(entry.view_mode, Some("grid".to_string()));
        assert_eq!(entry.sort_role, Some("name".to_string()));
    }

    /// サブツリー一括適用（#485）のスナップショットにアイコンサイズが載ること。
    /// `resolved_view_properties` は全フィールドを列挙する構造体リテラルなので、項目を足したのに
    /// ここへ繋がなければ「フォルダーには保存されるが子孫へは配られない」片落ちになる。
    #[test]
    fn test_resolved_view_properties_includes_icon_size() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    icon_size: Some("extra-large".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_view_properties("C:\\pics").icon_size,
            Some("extra-large".to_string())
        );
    }

    /// グループ表示の基準（#880）も view_mode と同じ階層フォールバック。
    #[test]
    fn test_resolved_group_role_folder_over_defaults() {
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                group_role: Some("type".to_string()),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    group_role: Some("modified".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_group_role("C:\\pics"),
            Some("modified".to_string())
        );
        assert_eq!(
            config.resolved_group_role("C:\\other"),
            Some("type".to_string())
        );
        assert_eq!(AppConfig::default().resolved_group_role("C:\\any"), None);
    }

    /// 「グループ化しない」は**キーを消さずに番兵値で保存する**（#880）。
    ///
    /// キーを消す実装だと、グローバル既定（`view_defaults.group_role`）でグループ化している
    /// ときにフォルダー個別の解除が上位へフォールバックして戻ってしまう。
    #[test]
    fn test_set_folder_group_role_none_overrides_the_global_default() {
        let mut config = AppConfig {
            view_defaults: Some(ViewProperties {
                group_role: Some("type".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        config.set_folder_group_role("C:\\pics".to_string(), None);
        assert_eq!(
            config.resolved_group_role("C:\\pics"),
            Some(GROUP_ROLE_NONE.to_string()),
            "解除は番兵値として残り、グローバル既定へは戻らない"
        );
        // 番兵値は `SortRole::from_config_str` が未知として弾く＝解決側でグループ化なしになる。
        assert_eq!(
            crate::application::item_model::SortRole::from_config_str(GROUP_ROLE_NONE),
            None
        );
    }

    /// グループ基準の保存は同じエントリの他項目を壊さない（#880）。
    #[test]
    fn test_set_folder_group_role_upsert_preserves_other_fields() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    sort_role: Some("name".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_group_role("C:\\pics".to_string(), Some("size".to_string()));
        let entry = config
            .folder_views
            .as_ref()
            .unwrap()
            .get("C:\\pics")
            .expect("pics entry");
        assert_eq!(entry.group_role, Some("size".to_string()));
        assert_eq!(entry.view_mode, Some("grid".to_string()));
        assert_eq!(entry.sort_role, Some("name".to_string()));
    }

    /// サブツリー一括適用（#485）のスナップショットにグループ基準が載ること（#880）。
    #[test]
    fn test_resolved_view_properties_includes_group_role() {
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    group_role: Some("modified".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_view_properties("C:\\pics").group_role,
            Some("modified".to_string())
        );
    }

    #[test]
    fn test_set_folder_view_mode_upsert_preserves_sort() {
        // view_mode の保存は既存のソート項目を保持する（#535 ⇄ #478 の同一エントリ共存）。
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_view_mode("C:\\pics".to_string(), "grid".to_string());
        let entry = config
            .folder_views
            .as_ref()
            .and_then(|v| v.get("C:\\pics"))
            .expect("pics entry");
        assert_eq!(entry.view_mode, Some("grid".to_string()));
        assert_eq!(entry.sort_role, Some("name".to_string()), "ソートは保持");
        assert_eq!(entry.sort_descending, Some(false));
    }

    #[test]
    fn test_resolved_show_hidden_folder_over_defaults() {
        // フォルダー個別がグローバル既定より優先される（#835）。
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                show_hidden: Some(false),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    show_hidden: Some(true),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert_eq!(config.resolved_show_hidden("C:\\pics"), Some(true));
        // 個別が無いパスはグローバル既定へフォールバック。
        assert_eq!(config.resolved_show_hidden("C:\\other"), Some(false));
    }

    #[test]
    fn test_resolved_show_hidden_none_when_unset() {
        let config = AppConfig::default();
        assert_eq!(config.resolved_show_hidden("C:\\any"), None);
    }

    #[test]
    fn test_set_folder_show_hidden_upsert_preserves_other_fields() {
        // show_hidden の保存は既存のソート・view_mode を保持する（#835 ⇄ #478/#535 の同一エントリ共存）。
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_show_hidden("C:\\pics".to_string(), true);
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "既存エントリを重複追加しない");
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(entry.show_hidden, Some(true));
        assert_eq!(entry.sort_role, Some("name".to_string()), "ソートは保持");
        assert_eq!(entry.view_mode, Some("grid".to_string()), "view_modeは保持");
    }

    #[test]
    fn test_set_folder_show_hidden_creates_entry_when_absent() {
        // 未登録パスへは新規エントリを作る。
        let mut config = AppConfig::default();
        config.set_folder_show_hidden("C:\\new".to_string(), true);
        assert_eq!(config.resolved_show_hidden("C:\\new"), Some(true));
    }

    #[test]
    fn test_resolved_visible_columns_folder_over_defaults() {
        // フォルダー個別がグローバル既定より優先される（#836）。
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    visible_columns: Some(vec!["name".to_string(), "size".to_string()]),
                    ..Default::default()
                },
            )])),
            view_defaults: Some(ViewProperties {
                visible_columns: Some(vec!["name".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_visible_columns("C:\\pics"),
            Some(vec!["name".to_string(), "size".to_string()]),
        );
        // 未登録フォルダーはグローバル既定へフォールバック。
        assert_eq!(
            config.resolved_visible_columns("C:\\other"),
            Some(vec!["name".to_string()]),
        );
    }

    #[test]
    fn test_resolved_visible_columns_none_when_unset() {
        // どこにも指定が無ければ None（呼び出し側でハードコード既定＝全列）。
        let config = AppConfig::default();
        assert_eq!(config.resolved_visible_columns("C:\\any"), None);
    }

    #[test]
    fn test_set_folder_visible_columns_upsert_preserves_other_fields() {
        // visible_columns の保存は既存のソート・view_mode を保持する（#836 ⇄ #478/#535 の共存）。
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_visible_columns(
            "C:\\pics".to_string(),
            vec!["name".to_string(), "modified".to_string()],
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "既存エントリを重複追加しない");
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(
            entry.visible_columns,
            Some(vec!["name".to_string(), "modified".to_string()])
        );
        assert_eq!(entry.sort_role, Some("name".to_string()), "ソートは保持");
        assert_eq!(entry.view_mode, Some("grid".to_string()), "view_modeは保持");
    }

    #[test]
    fn test_set_folder_visible_columns_creates_entry_when_absent() {
        // 未登録パスへは新規エントリを作る。
        let mut config = AppConfig::default();
        config.set_folder_visible_columns("C:\\new".to_string(), vec!["name".to_string()]);
        assert_eq!(
            config.resolved_visible_columns("C:\\new"),
            Some(vec!["name".to_string()])
        );
    }

    #[test]
    fn test_set_folder_sort_updates_existing_and_preserves_other_fields() {
        // 既存エントリはソートのみ更新し、将来項目（ここでは column_widths）を保持する。
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    column_widths: Some(BTreeMap::from([("name".to_string(), 250)])),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_sort(
            "C:\\pics".to_string(),
            "modified".to_string(),
            true,
            Vec::new(),
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "既存エントリを重複追加しない");
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(entry.sort_role, Some("modified".to_string()));
        assert_eq!(entry.sort_descending, Some(true));
        assert_eq!(
            entry.column_widths,
            Some(BTreeMap::from([("name".to_string(), 250)])),
            "ソート以外の将来項目は保持される"
        );
    }

    #[test]
    fn test_resolved_column_widths_folder_overlays_defaults_per_column() {
        // グローバル既定に、フォルダー個別を列単位でオーバーレイする（#834）。
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                column_widths: Some(BTreeMap::from([
                    ("name".to_string(), 200),
                    ("size".to_string(), 100),
                ])),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    column_widths: Some(BTreeMap::from([("name".to_string(), 320)])),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        // name はフォルダー個別、size は既定へフォールバック。
        assert_eq!(
            config.resolved_column_widths("C:\\pics"),
            Some(BTreeMap::from([
                ("name".to_string(), 320),
                ("size".to_string(), 100),
            ]))
        );
        // 未登録フォルダーは既定のみ。
        assert_eq!(
            config.resolved_column_widths("C:\\other"),
            Some(BTreeMap::from([
                ("name".to_string(), 200),
                ("size".to_string(), 100),
            ]))
        );
    }

    #[test]
    fn test_resolved_column_widths_none_when_unset() {
        let config = AppConfig::default();
        assert_eq!(config.resolved_column_widths("C:\\any"), None);
    }

    #[test]
    fn test_set_folder_column_widths_upsert_preserves_other_fields() {
        // 列幅の保存は既存のソート・他の列幅を保持し、与えた列だけ上書きする（#834 ⇄ #478 共存）。
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    column_widths: Some(BTreeMap::from([
                        ("name".to_string(), 200),
                        ("size".to_string(), 100),
                    ])),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.set_folder_column_widths(
            "C:\\pics".to_string(),
            BTreeMap::from([("name".to_string(), 320)]),
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "既存エントリを重複追加しない");
        let entry = views.get("C:\\pics").expect("pics entry");
        assert_eq!(entry.sort_role, Some("name".to_string()), "ソートは保持");
        assert_eq!(
            entry.column_widths,
            Some(BTreeMap::from([
                ("name".to_string(), 320), // 上書き
                ("size".to_string(), 100), // 保持
            ]))
        );
    }

    #[test]
    fn test_set_folder_column_widths_creates_entry_when_absent() {
        let mut config = AppConfig::default();
        config.set_folder_column_widths(
            "C:\\new".to_string(),
            BTreeMap::from([("name".to_string(), 300)]),
        );
        assert_eq!(
            config.resolved_column_widths("C:\\new"),
            Some(BTreeMap::from([("name".to_string(), 300)]))
        );
    }

    #[test]
    fn test_resolved_view_properties_composes_folder_over_defaults() {
        // 実効ビュー設定は各項目 folder→defaults で解決して合成する（#485 スナップショット）。
        let config = AppConfig {
            view_defaults: Some(ViewProperties {
                view_mode: Some("details".to_string()),
                sort_role: Some("name".to_string()),
                sort_descending: Some(false),
                show_hidden: Some(false),
                column_widths: Some(BTreeMap::from([
                    ("name".to_string(), 200),
                    ("size".to_string(), 100),
                ])),
                ..Default::default()
            }),
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    sort_role: Some("size".to_string()),
                    sort_descending: Some(true),
                    column_widths: Some(BTreeMap::from([("name".to_string(), 320)])),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let props = config.resolved_view_properties("C:\\pics");
        assert_eq!(props.view_mode, Some("grid".to_string()));
        assert_eq!(props.sort_role, Some("size".to_string()));
        assert_eq!(props.sort_descending, Some(true));
        assert_eq!(props.show_hidden, Some(false), "個別に無いのでdefaults");
        // column_widths は列単位オーバーレイ（name=個別320, size=defaults100）。
        assert_eq!(
            props.column_widths,
            Some(BTreeMap::from([
                ("name".to_string(), 320),
                ("size".to_string(), 100),
            ]))
        );
    }

    #[test]
    fn test_resolved_view_properties_all_none_when_unset() {
        // どこにも設定が無ければ全項目 None（＝各項目ハードコード既定へ落ちている状態）。
        let config = AppConfig::default();
        let props = config.resolved_view_properties("C:\\any");
        assert_eq!(props, ViewProperties::default());
    }

    #[test]
    fn test_apply_view_properties_to_replaces_whole_entry() {
        // 全置換: 子孫の既存エントリを props で丸ごと置き換える（他項目は保持しない）。
        let snapshot = ViewProperties {
            sort_role: Some("modified".to_string()),
            sort_descending: Some(true),
            ..Default::default()
        };
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics\\sub".to_string(),
                ViewProperties {
                    // 子孫が持っていた独自設定（置換で消える）。
                    view_mode: Some("grid".to_string()),
                    visible_columns: Some(vec!["name".to_string()]),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.apply_view_properties_to("C:\\pics\\sub".to_string(), &snapshot);
        let entry = config
            .folder_views
            .as_ref()
            .and_then(|v| v.get("C:\\pics\\sub"))
            .expect("entry");
        assert_eq!(entry, &snapshot, "エントリ全体が snapshot に置換される");
        assert_eq!(entry.view_mode, None, "子孫の旧view_modeは消える");
        assert_eq!(entry.visible_columns, None, "子孫の旧列設定も消える");
    }

    #[test]
    fn test_apply_view_properties_to_creates_entry_when_absent() {
        // 未登録の子孫パスには新規エントリを作る。
        let snapshot = ViewProperties {
            sort_role: Some("size".to_string()),
            sort_descending: Some(false),
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.apply_view_properties_to("C:\\new\\deep".to_string(), &snapshot);
        assert_eq!(
            config.resolved_sort("C:\\new\\deep"),
            Some(("size".to_string(), false, Vec::new()))
        );
    }

    /// 旧綴りのキーがあるときに今の綴りで適用すると、1 件だけに付け替わり中身が props と
    /// 等しくなる（#2302）。
    #[test]
    fn apply_view_properties_to_rekeys_legacy_spelling() {
        let props = ViewProperties {
            sort_role: Some("size".to_string()),
            ..Default::default()
        };
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file:///C:/work/Foo".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.apply_view_properties_to("file:///C:/Work/foo".to_string(), &props);
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 1, "旧綴りが残ってはいけない: {views:?}");
        let entry = views.get("file:///C:/Work/foo").expect("今の綴りのキー");
        assert_eq!(entry, &props);
    }

    /// 一括版は旧綴りの付け替えを保ちつつ、大量件数でも二乗にならない（#2302）。
    #[test]
    fn apply_view_properties_to_many_rekeys_and_scales() {
        let props = ViewProperties {
            sort_role: Some("size".to_string()),
            ..Default::default()
        };
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "file:///C:/work/Foo".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        config.apply_view_properties_to_many(
            [
                "file:///C:/Work/foo".to_string(),
                "file:///C:/other/a".to_string(),
                "file:///C:/other/b".to_string(),
            ],
            &props,
        );
        let views = config.folder_views.as_ref().expect("present");
        assert_eq!(views.len(), 3, "旧綴りが残ってはいけない: {views:?}");
        assert!(!views.contains_key("file:///C:/work/Foo"));
        for key in [
            "file:///C:/Work/foo",
            "file:///C:/other/a",
            "file:///C:/other/b",
        ] {
            assert_eq!(views.get(key), Some(&props), "{key}");
        }

        let mut config = AppConfig::default();
        let urls: Vec<String> = (0..5000).map(|i| format!("file:///C:/t/d{i}")).collect();
        let start = std::time::Instant::now();
        config.apply_view_properties_to_many(urls, &props);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "二乗の走査に戻ると 5000 件で 1 秒を超える: {:?}",
            start.elapsed()
        );
        assert!(config.folder_views.as_ref().expect("present").len() >= 5000);
    }

    /// 既定へ戻す（#1492）: 当該フォルダーのエントリだけが消え、他のフォルダーとグローバル既定は
    /// 残る。戻り値は「実際に消えたか」。
    ///
    /// 消えた後の解決はグローバル既定へ落ちる——ハードコード既定まで落ちるのではない。ここを
    /// `view_defaults` ごと消す実装にすると、1 フォルダーの取り消しが全フォルダーに効いてしまう。
    #[test]
    fn test_clear_folder_view_removes_only_that_folder() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    "C:\\pics".to_string(),
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        icon_size: Some("extra-large".to_string()),
                        // 「グループ化しない」を明示保存した状態（番兵）。項目ごとに None を
                        // 書き戻す実装では消せない値で、エントリ削除でしか既定へ戻らない。
                        group_role: Some(GROUP_ROLE_NONE.to_string()),
                        show_hidden: Some(true),
                        ..Default::default()
                    },
                ),
                (
                    "C:\\docs".to_string(),
                    ViewProperties {
                        view_mode: Some("details".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            view_defaults: Some(ViewProperties {
                view_mode: Some("grid".to_string()),
                group_role: Some("type".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        assert!(config.clear_folder_view("C:\\pics"), "消えたら true");

        assert_eq!(config.folder_view("C:\\pics"), None, "エントリごと消える");
        // 番兵で潰していたグループ化がグローバル既定へ戻る（キーを残す実装なら "none" のまま）。
        assert_eq!(
            config.resolved_group_role("C:\\pics"),
            Some("type".to_string()),
            "消した後はグローバル既定へ落ちる"
        );
        assert_eq!(
            config.resolved_show_hidden("C:\\pics"),
            None,
            "既定に無い項目は未指定へ戻る"
        );
        // 巻き込み防止。
        assert_eq!(
            config.resolved_view_mode("C:\\docs"),
            Some("details".to_string()),
            "他のフォルダーの個別設定は残る"
        );
        assert!(config.view_defaults.is_some(), "グローバル既定は残る");
    }

    #[test]
    fn test_clear_folder_view_reports_absent_entry() {
        // 未登録フォルダー: 何も起きず false。呼び出し側はこれで「戻すものが無かった」を返す。
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\docs".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(!config.clear_folder_view("C:\\pics"));
        assert!(
            config.folder_view("C:\\docs").is_some(),
            "巻き添えで消さない"
        );

        // `folder_views` がそもそも無い設定でも落ちない。
        let mut empty = AppConfig::default();
        assert!(!empty.clear_folder_view("C:\\pics"));
    }

    /// 最後の 1 件を消したら `folder_views` は `None` へ畳む（#1492）。
    ///
    /// `skip_serializing_if = "Option::is_none"` が効くのは `None` のときだけなので、空の
    /// `BTreeMap` を残すと `config.toml` に空テーブルが書き出される。
    #[test]
    fn test_clear_folder_view_collapses_empty_map() {
        let mut config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\pics".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        assert!(config.clear_folder_view("C:\\pics"));
        assert!(config.folder_views.is_none(), "空マップは None へ畳む");

        let toml_str = toml::to_string(&config).expect("serialize");
        assert!(
            !toml_str.contains("folder_views"),
            "空テーブルが書き出されている: {toml_str}"
        );
    }

    #[test]
    fn test_window_config_with_tabs() {
        let mut config = AppConfig::default();
        config.window.left_tabs = Some(vec!["C:\\".to_string(), "D:\\".to_string()]);
        config.window.left_active_tab_index = Some(1);
        config.window.right_tabs = Some(vec!["E:\\".to_string()]);
        config.window.right_active_tab_index = Some(0);

        let loaded = roundtrip(config);

        assert_eq!(loaded.window.left_tabs.as_ref().unwrap().len(), 2);
        assert_eq!(loaded.window.left_tabs.as_ref().unwrap()[0], "C:\\");
        assert_eq!(loaded.window.left_active_tab_index, Some(1));
        assert_eq!(loaded.window.right_tabs.as_ref().unwrap().len(), 1);
        assert_eq!(loaded.window.right_active_tab_index, Some(0));
    }

    /// アクセス権の設定は**それぞれ自分のキーだけ**を読む（#1583）。
    ///
    /// 2 つのアクセサは形が同じで、書き写しでキーを取り違えても型は通る——コピーの設定で移動が
    /// 動くと、「コピー元の権限を保持する」を選んだだけで移動が継承し直しを始める。片方だけを
    /// 立てた config で交差を落とす。
    #[test]
    fn the_two_acl_settings_read_their_own_key() {
        use crate::domain::acl::{AclAction, CopyAclChoice, MoveAclChoice};

        let copy_only = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: Some(CopyAclChoice::Preserve.as_config_str().to_string()),
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert_eq!(copy_only.copy_acl_action(), AclAction::PreserveFromSource);
        assert_eq!(copy_only.move_acl_action(), AclAction::SystemDefault);

        let move_only = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: Some(MoveAclChoice::Reinherit.as_config_str().to_string()),
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert_eq!(move_only.move_acl_action(), AclAction::ReinheritAtDest);
        assert_eq!(move_only.copy_acl_action(), AclAction::SystemDefault);

        // セクションごと無い旧 config は両方とも現行挙動。
        let none = AppConfig::default();
        assert_eq!(none.copy_acl_action(), AclAction::SystemDefault);
        assert_eq!(none.move_acl_action(), AclAction::SystemDefault);
    }

    /// `[file_operations]` は TOML を往復する（#1583）。
    #[test]
    fn file_operations_round_trips_through_toml() {
        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: Some("preserve".to_string()),
                move_acl: Some("reinherit".to_string()),
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let file_operations = loaded
            .file_operations
            .expect("[file_operations] が消えている");
        assert_eq!(file_operations.copy_acl.as_deref(), Some("preserve"));
        assert_eq!(file_operations.move_acl.as_deref(), Some("reinherit"));
    }

    /// 無人モード（#1448）の綴りは TOML を往復し、`AppConfig` の窓口が方針まで解く。
    #[test]
    fn the_unattended_policy_round_trips_through_toml() {
        use crate::domain::job_ui::UnattendedPolicy;

        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: Some(UnattendedPolicy::KeepNewer.as_config_str().to_string()),
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        assert_eq!(
            loaded.unattended_policy(),
            Some(UnattendedPolicy::KeepNewer)
        );
    }

    /// 更新日時の許容誤差（#1485）は TOML を往復し、`AppConfig` の窓口が値まで解く。
    ///
    /// **`0` を書いたら `0` が返る**ことまで見る——`skip_serializing_if = "Option::is_none"`
    /// を付けているので、書き出し側で `Some(0)` を `None` へ畳む実装にしてしまうと、厳密比較を
    /// 選んだ設定が次の起動で既定の 2 秒へ戻る（保存はできるが読めない）。
    #[test]
    fn the_timestamp_tolerance_round_trips_through_toml() {
        use crate::domain::timestamp_tolerance::{DEFAULT_TOLERANCE_SECS, TimestampTolerance};

        // セクションごと無い旧 config は既定の 2 秒。
        assert_eq!(
            AppConfig::default().timestamp_tolerance().as_secs(),
            DEFAULT_TOLERANCE_SECS
        );

        for secs in [0u32, 2, 3600] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    flatten_separator: None,
                    copy_acl: None,
                    move_acl: None,
                    preserve_dir_timestamps: None,
                    parallel_transfers: None,
                    verify_after_copy: None,
                    verify_after_move: None,
                    attention_flash_taskbar: None,
                    attention_restore_minimized: None,
                    paste_name_format: None,
                    clipboard_history_size: None,
                    unattended: None,
                    timestamp_tolerance_secs: Some(secs),
                    virtual_trash_days: None,
                    virtual_trash_max_mb: None,
                    operation_log_max_entries: None,
                }),
                ..Default::default()
            };
            let loaded = roundtrip(config);
            assert_eq!(
                loaded.timestamp_tolerance(),
                TimestampTolerance::from_secs(secs),
                "{secs}"
            );
        }

        // 上限を超える値は読み出しでクランプされる（設定ファイルは手で書ける）。
        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: Some(u32::MAX),
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            roundtrip(config).timestamp_tolerance().as_secs(),
            crate::domain::timestamp_tolerance::MAX_TOLERANCE_SECS
        );
    }

    /// 仮想ごみ箱の保持日数（#1434）は未設定で 7、`0` は無効、上限 3650 にクランプされる。
    #[test]
    fn virtual_trash_days_defaults_and_zero_disables() {
        assert_eq!(AppConfig::default().virtual_trash_days(), 7);
        let with = |d: Option<u32>| AppConfig {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_days: d,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(with(Some(0)).virtual_trash_days(), 0);
        assert_eq!(with(Some(30)).virtual_trash_days(), 30);
        assert_eq!(with(Some(u32::MAX)).virtual_trash_days(), 3650);
    }

    /// 操作ログの保持件数（#1449）は未設定で 1000、`0` は無効、上限 100000 にクランプされる。
    #[test]
    fn operation_log_max_entries_defaults_and_zero_disables() {
        assert_eq!(AppConfig::default().operation_log_max_entries(), 1000);
        let with = |n: Option<u32>| AppConfig {
            file_operations: Some(FileOperationsConfig {
                operation_log_max_entries: n,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(with(Some(0)).operation_log_max_entries(), 0);
        assert_eq!(with(Some(50)).operation_log_max_entries(), 50);
        assert_eq!(with(Some(u32::MAX)).operation_log_max_entries(), 100_000);
    }

    /// 仮想ごみ箱の上限（#1434）は未設定で 1024 MiB、MiB 値を 1..=1048576 にクランプして換算する。
    #[test]
    fn virtual_trash_max_bytes_defaults_and_clamps() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(AppConfig::default().virtual_trash_max_bytes(), 1024 * MIB);
        let with = |m: Option<u64>| AppConfig {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_max_mb: m,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(with(Some(0)).virtual_trash_max_bytes(), MIB);
        assert_eq!(with(Some(5)).virtual_trash_max_bytes(), 5 * MIB);
        assert_eq!(
            with(Some(u64::MAX)).virtual_trash_max_bytes(),
            1_048_576 * MIB
        );
    }

    /// クリップボード履歴の世代数（#1433）は未設定で 15、`0` はそのまま、上限 100 へクランプする。
    #[test]
    fn clipboard_history_size_defaults_and_clamps() {
        assert_eq!(AppConfig::default().clipboard_history_size(), 15);
        let size = |n: u32| -> usize {
            let config: AppConfig = toml::from_str(&format!(
                "[file_operations]\nclipboard_history_size = {n}\n"
            ))
            .unwrap();
            config.clipboard_history_size()
        };
        assert_eq!(size(0), 0);
        assert_eq!(size(1000), 100);
        assert_eq!(size(7), 7);
    }

    #[test]
    fn clipboard_history_size_round_trips() {
        let config: AppConfig =
            toml::from_str("[file_operations]\nclipboard_history_size = 7\n").unwrap();
        assert_eq!(roundtrip(config).clipboard_history_size(), 7);
    }

    /// スマートペーストの名前書式（#1367）は未設定なら `None`、設定すれば TOML を往復して残る。
    #[test]
    fn paste_name_format_round_trips() {
        assert_eq!(AppConfig::default().paste_name_format(), None);
        let config: AppConfig =
            toml::from_str("[file_operations]\npaste_name_format = \"memo-%Y\"\n").unwrap();
        assert_eq!(config.paste_name_format(), Some("memo-%Y"));
        assert_eq!(roundtrip(config).paste_name_format(), Some("memo-%Y"));
    }

    /// 並列実行（#1475）は `None`/`Some(false)` が既定（＝直列）で、`Some(true)` のときだけ効く。
    #[test]
    fn parallel_transfers_defaults_to_false() {
        assert!(!AppConfig::default().parallel_transfers());

        let disabled = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: Some(false),
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert!(!disabled.parallel_transfers());

        let enabled = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: Some(true),
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        assert!(enabled.parallel_transfers());
    }

    /// コピー後の検証（#1387）は未設定が false（既定・現行挙動）で、TOML の
    /// `verify_after_copy = true` を読める。
    #[test]
    fn verify_after_copy_defaults_to_false_and_reads_toml() {
        assert!(!AppConfig::default().verify_after_copy());

        let enabled: AppConfig = toml::from_str(
            "[file_operations]
verify_after_copy = true
",
        )
        .unwrap();
        assert!(enabled.verify_after_copy());

        let disabled: AppConfig = toml::from_str(
            "[file_operations]
verify_after_copy = false
",
        )
        .unwrap();
        assert!(!disabled.verify_after_copy());

        // 他のキーだけのセクションでも既定は false。
        let other: AppConfig = toml::from_str(
            "[file_operations]
parallel_transfers = true
",
        )
        .unwrap();
        assert!(!other.verify_after_copy());
    }

    /// 注意喚起の 2 キー（#2669）は未設定・`Some(false)`・`Some(true)` を bool に写し、互いに独立。
    #[test]
    fn attention_flags_default_to_false() {
        let default = AppConfig::default();
        assert!(!default.attention_flash_taskbar());
        assert!(!default.attention_restore_minimized());

        let make = |flash, restore| AppConfig {
            file_operations: Some(FileOperationsConfig {
                attention_flash_taskbar: flash,
                attention_restore_minimized: restore,
                ..Default::default()
            }),
            ..Default::default()
        };
        let off = make(Some(false), Some(false));
        assert!(!off.attention_flash_taskbar());
        assert!(!off.attention_restore_minimized());
        let flash_only = make(Some(true), None);
        assert!(flash_only.attention_flash_taskbar());
        assert!(!flash_only.attention_restore_minimized());
        let restore_only = make(None, Some(true));
        assert!(!restore_only.attention_flash_taskbar());
        assert!(restore_only.attention_restore_minimized());

        let from_toml: AppConfig = toml::from_str(
            "[file_operations]\nattention_flash_taskbar = true\nattention_restore_minimized = true\n",
        )
        .unwrap();
        assert!(from_toml.attention_flash_taskbar());
        assert!(from_toml.attention_restore_minimized());
    }

    /// 移動前の検証（#2621）は未設定が false（既定・現行挙動）で、TOML の
    /// `verify_after_move = true` を読め、コピー側のキーとは独立している。
    #[test]
    fn verify_after_move_defaults_to_false_and_reads_toml() {
        assert!(!AppConfig::default().verify_after_move());

        let enabled: AppConfig = toml::from_str(
            "[file_operations]
verify_after_move = true
",
        )
        .unwrap();
        assert!(enabled.verify_after_move());
        assert!(!enabled.verify_after_copy());

        let disabled: AppConfig = toml::from_str(
            "[file_operations]
verify_after_move = false
verify_after_copy = true
",
        )
        .unwrap();
        assert!(!disabled.verify_after_move());
        assert!(disabled.verify_after_copy());

        let other: AppConfig = toml::from_str(
            "[file_operations]
parallel_transfers = true
",
        )
        .unwrap();
        assert!(!other.verify_after_move());
    }

    /// 操作確認ポリシー（#1484）は TOML を往復し、`AppConfig` の窓口が方針まで解く。
    ///
    /// **保存した綴りがそのまま読み戻ることを見る**——`[confirmations]` は真偽値と文字列が
    /// 混ざるので、フィールド名の写し間違いは「保存はできるが読めない」（＝次の起動で既定へ
    /// 戻る）という形でしか現れない。
    #[test]
    fn the_confirmation_policy_round_trips_through_toml() {
        use crate::domain::confirm_policy::{ConfirmableOp, UnmarkedAction};

        let config = AppConfig {
            confirmations: Some(ConfirmationsConfig {
                before_copy: Some(true),
                before_move: Some(true),
                before_delete: Some(false),
                before_permanent_delete: Some(true),
                unmarked_action: Some(UnmarkedAction::Mark.as_config_str().to_string()),
                ask_transfer_destination: Some(true),
            }),
            ..Default::default()
        };
        let policy = roundtrip(config).confirmation_policy();
        assert!(policy.before(ConfirmableOp::Copy));
        assert!(policy.before(ConfirmableOp::Move));
        assert!(!policy.before(ConfirmableOp::Delete));
        assert!(policy.before(ConfirmableOp::PermanentDelete));
        assert_eq!(policy.unmarked, UnmarkedAction::Mark);
        assert!(policy.asks_transfer_destination());
    }

    /// **セクションの無い設定は現行挙動**（#1484）。削除だけ確認し、マークが無ければ
    /// カーソル行を対象にする。旧 config を開いた利用者の操作が黙って変わらないこと。
    #[test]
    fn an_absent_confirmations_section_is_the_current_behaviour() {
        use crate::domain::confirm_policy::{ConfirmableOp, ConfirmationPolicy, UnmarkedAction};

        let loaded = roundtrip(AppConfig::default());
        assert!(loaded.confirmations.is_none(), "空のセクションを書き出した");
        let policy = loaded.confirmation_policy();
        assert_eq!(policy, ConfirmationPolicy::default());
        assert!(!policy.before(ConfirmableOp::Copy));
        assert!(policy.before(ConfirmableOp::Delete));
        assert_eq!(policy.unmarked, UnmarkedAction::Operate);
        assert!(!policy.asks_transfer_destination());
    }

    /// **セクションの無い設定・`"off"`・打ち間違いは「確認する」**（#1448）。
    ///
    /// 既定が無人側へ倒れると、設定を触っていない利用者のコピーが黙って既存を壊す。
    #[test]
    fn an_absent_or_unreadable_unattended_setting_asks() {
        assert_eq!(AppConfig::default().unattended_policy(), None);

        for value in [
            Some(crate::domain::job_ui::UnattendedPolicy::OFF.to_string()),
            Some("Overwrite".to_string()),
            None,
        ] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    flatten_separator: None,
                    copy_acl: None,
                    move_acl: None,
                    preserve_dir_timestamps: None,
                    parallel_transfers: None,
                    verify_after_copy: None,
                    verify_after_move: None,
                    attention_flash_taskbar: None,
                    attention_restore_minimized: None,
                    paste_name_format: None,
                    clipboard_history_size: None,
                    unattended: value.clone(),
                    timestamp_tolerance_secs: None,
                    virtual_trash_days: None,
                    virtual_trash_max_mb: None,
                    operation_log_max_entries: None,
                }),
                ..Default::default()
            };
            assert_eq!(config.unattended_policy(), None, "{value:?}");
        }
    }

    /// 集中複写の区切り文字（#1479）は TOML を往復し、`AppConfig` の窓口が 1 文字まで解く。
    #[test]
    fn the_flatten_separator_round_trips_through_toml() {
        for spelling in ["-", "＋", "."] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    flatten_separator: Some(spelling.to_string()),
                    copy_acl: None,
                    move_acl: None,
                    preserve_dir_timestamps: None,
                    parallel_transfers: None,
                    verify_after_copy: None,
                    verify_after_move: None,
                    attention_flash_taskbar: None,
                    attention_restore_minimized: None,
                    paste_name_format: None,
                    clipboard_history_size: None,
                    unattended: None,
                    timestamp_tolerance_secs: None,
                    virtual_trash_days: None,
                    virtual_trash_max_mb: None,
                    operation_log_max_entries: None,
                }),
                ..Default::default()
            };
            assert_eq!(
                roundtrip(config).flatten_separator(),
                spelling.chars().next().expect("1 文字"),
                "{spelling:?}"
            );
        }
    }

    /// **セクションの無い設定・空・2 文字以上・ファイル名に使えない 1 文字はすべて既定**
    /// （#1479）。
    ///
    /// ここで落とさなくても畳んだ名前の実名検査が拾うが、そちらへ落ちると「設定したのに
    /// 名前が畳まれない」という分かりにくい形になる。設定の解釈で倒しておく。
    #[test]
    fn an_unusable_flatten_separator_falls_back_to_the_default() {
        use crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR;

        assert_eq!(
            AppConfig::default().flatten_separator(),
            DEFAULT_FLATTEN_SEPARATOR
        );

        for value in [
            Some(String::new()),
            Some("__".to_string()),
            Some("/".to_string()),
            Some("\\".to_string()),
            Some(":".to_string()),
            Some("*".to_string()),
            None,
        ] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    flatten_separator: value.clone(),
                    copy_acl: None,
                    move_acl: None,
                    preserve_dir_timestamps: None,
                    parallel_transfers: None,
                    verify_after_copy: None,
                    verify_after_move: None,
                    attention_flash_taskbar: None,
                    attention_restore_minimized: None,
                    paste_name_format: None,
                    clipboard_history_size: None,
                    unattended: None,
                    timestamp_tolerance_secs: None,
                    virtual_trash_days: None,
                    virtual_trash_max_mb: None,
                    operation_log_max_entries: None,
                }),
                ..Default::default()
            };
            assert_eq!(
                config.flatten_separator(),
                DEFAULT_FLATTEN_SEPARATOR,
                "{value:?}"
            );
        }
    }

    // ===== ダブルクリックの修飾キー別コマンド割当（#1737）=====

    #[test]
    fn navigation_double_click_roundtrip() {
        let mut double_click = BTreeMap::new();
        double_click.insert("Ctrl".to_string(), "open-in-new-tab".to_string());
        double_click.insert("Alt+Shift".to_string(), "properties".to_string());
        let config = AppConfig {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: Some(true),
                double_click: Some(double_click.clone()),
                remember_drive_dirs: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let nav = loaded.navigation.expect("navigation should be present");
        assert_eq!(nav.blank_double_click_go_up, Some(true));
        assert_eq!(nav.double_click, Some(double_click));
    }

    // ===== マウスジェスチャ（#1436）=====

    /// `[command_bar]` は書いた文字列をそのまま保持する（不明名・表記ゆれも正規化して書き戻さない）。
    /// セクションが無ければ出力にも出ない。
    #[test]
    fn command_bar_roundtrips_names_verbatim() {
        let toml_str = r#"
[command_bar]
primary = ["copy", "no-such", "Separator"]
"#;
        let loaded: AppConfig = toml::from_str(toml_str).expect("parse");
        let cb = loaded.command_bar.clone().expect("command_bar");
        assert_eq!(
            cb.primary,
            Some(vec![
                "copy".to_string(),
                "no-such".to_string(),
                "Separator".to_string()
            ])
        );
        assert_eq!(cb.overflow, None);
        let again = roundtrip(loaded);
        assert_eq!(again.command_bar, Some(cb));

        let out = toml::to_string(&AppConfig::default()).expect("serialize");
        assert!(!out.contains("command_bar"), "{out}");
    }

    #[test]
    fn mouse_gestures_roundtrip() {
        let mut bindings = BTreeMap::new();
        bindings.insert("UD".to_string(), "refresh".to_string());
        let config = AppConfig {
            mouse_gestures: Some(MouseGestureConfig {
                enabled: Some(false),
                on_items: Some("gesture".to_string()),
                bindings: Some(bindings.clone()),
            }),
            ..Default::default()
        };
        let loaded = roundtrip(config);
        let mg = loaded
            .mouse_gestures
            .expect("mouse_gestures should be present");
        assert_eq!(mg.enabled, Some(false));
        assert_eq!(mg.on_items.as_deref(), Some("gesture"));
        assert_eq!(mg.bindings, Some(bindings));
    }

    #[test]
    fn gesture_on_items_unknown_falls_back_to_drag() {
        for value in [None, Some(""), Some("nope"), Some("DRAG")] {
            let config = AppConfig {
                mouse_gestures: Some(MouseGestureConfig {
                    enabled: None,
                    on_items: value.map(str::to_string),
                    bindings: None,
                }),
                ..Default::default()
            };
            assert_eq!(config.gesture_on_items(), GestureOnItems::Drag, "{value:?}");
        }
        // "gesture"（大文字小文字無視）だけが Gesture。
        let config = AppConfig {
            mouse_gestures: Some(MouseGestureConfig {
                enabled: None,
                on_items: Some("Gesture".to_string()),
                bindings: None,
            }),
            ..Default::default()
        };
        assert_eq!(config.gesture_on_items(), GestureOnItems::Gesture);
    }

    #[test]
    fn mouse_gestures_enabled_defaults_true() {
        assert!(AppConfig::default().mouse_gestures_enabled());
        let config = AppConfig {
            mouse_gestures: Some(MouseGestureConfig {
                enabled: Some(false),
                on_items: None,
                bindings: None,
            }),
            ..Default::default()
        };
        assert!(!config.mouse_gestures_enabled());
    }

    /// ドライブごとの最終訪問ディレクトリ記憶（#1350）の既定は有効。
    #[test]
    fn remember_drive_dirs_defaults_true() {
        assert!(AppConfig::default().remember_drive_dirs());
        let config = AppConfig {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: None,
                remember_drive_dirs: Some(false),
                double_click: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!config.remember_drive_dirs());
    }

    /// `drive_last_dirs` が無い旧 `[history]` セクションも読める（#1289 と同じ規約）。
    #[test]
    fn test_history_without_drive_last_dirs_falls_back_to_empty() {
        let toml_str = r#"
[history]
history = ["C:\\old"]
current_index = 0
input_history = []
"#;
        let loaded: AppConfig =
            toml::from_str(toml_str).expect("drive_last_dirs を欠く既存設定が読めるべき");
        let history = loaded.history.expect("history should be present");
        assert_eq!(history.history, vec!["C:\\old".to_string()]);
        assert!(history.drive_last_dirs.is_empty());
    }

    /// タブの色分け・カスタム名（#1437）は TOML 往復で値が保たれる。
    #[test]
    fn tab_decorations_roundtrip() {
        let config = AppConfig {
            tab_decorations: Some(vec![
                TabDecorationEntry {
                    path: "file:///C:/work".to_string(),
                    color: Some("red".to_string()),
                    label: Some("仕事".to_string()),
                },
                TabDecorationEntry {
                    path: "file:///C:/private".to_string(),
                    color: Some("blue".to_string()),
                    label: None,
                },
            ]),
            ..Default::default()
        };

        let loaded = roundtrip(config);
        let decorations = loaded
            .tab_decorations
            .expect("tab_decorations should be present");
        assert_eq!(decorations.len(), 2);
        assert_eq!(decorations[0].path, "file:///C:/work");
        assert_eq!(decorations[0].color.as_deref(), Some("red"));
        assert_eq!(decorations[0].label.as_deref(), Some("仕事"));
        assert_eq!(decorations[1].path, "file:///C:/private");
        assert_eq!(decorations[1].color.as_deref(), Some("blue"));
        assert_eq!(decorations[1].label, None);
    }

    /// `path` を欠く `tab_decorations` エントリは、そのエントリだけ捨てられ、設定ファイル
    /// 全体は既定へ落ちない（#1289 と同じ方針、`deserialize_tab_decorations` を参照）。
    #[test]
    fn tab_decoration_without_path_is_dropped_alone() {
        let toml_str = r#"
[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true

[[tab_decorations]]
color = "red"
label = "パス無し"

[[tab_decorations]]
path = "file:///C:/ok"
color = "blue"
"#;
        let loaded: AppConfig =
            toml::from_str(toml_str).expect("path を欠くエントリがあっても全体は読めるべき");
        // 他のキーが既定へ落ちていないこと。
        assert_eq!(loaded.window.width, 1024);
        let decorations = loaded
            .tab_decorations
            .expect("tab_decorations should be present");
        assert_eq!(decorations.len(), 1, "path を欠くエントリだけが捨てられる");
        assert_eq!(decorations[0].path, "file:///C:/ok");
        assert_eq!(decorations[0].color.as_deref(), Some("blue"));
    }

    /// フォルダーごとの最後のカーソル位置（#1405）を記憶するかは**未設定で有効**。
    /// これが無いと、既定のまま何も設定していない利用者の復元が効かなくなる。
    #[test]
    fn remember_cursor_positions_defaults_true() {
        assert!(AppConfig::default().remember_cursor_positions());
        let config = AppConfig {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: None,
                remember_drive_dirs: None,
                double_click: None,
                remember_cursor_positions: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!config.remember_cursor_positions());
    }

    /// `cursor_positions` が無い旧 `[history]` セクションも読める（#1289 と同じ規約）。
    /// これが無いと、#1405 より前に書かれた設定ファイルの `[history]` セクション全体が
    /// 既定へ落ちる。
    #[test]
    fn history_without_cursor_positions_is_readable() {
        let toml_str = r#"
[history]
history = ["C:\\old"]
current_index = 0
input_history = []
"#;
        let loaded: AppConfig =
            toml::from_str(toml_str).expect("cursor_positions を欠く既存設定が読めるべき");
        let history = loaded.history.expect("history should be present");
        assert_eq!(history.history, vec!["C:\\old".to_string()]);
        assert!(history.cursor_positions.is_empty());
    }

    #[test]
    fn network_reachability_timeout_default_zero_and_clamp() {
        let with = |ms: Option<u32>| AppConfig {
            network: Some(NetworkConfig {
                reachability_timeout_ms: ms,
            }),
            ..AppConfig::default()
        };
        // セクションごと無い・値が無いは既定。
        assert_eq!(AppConfig::default().network_reachability_timeout_ms(), 2500);
        assert_eq!(with(None).network_reachability_timeout_ms(), 2500);
        // 0 は無効（丸めない）。
        assert_eq!(with(Some(0)).network_reachability_timeout_ms(), 0);
        // それ以外は 100..=10000 へ。
        assert_eq!(with(Some(1)).network_reachability_timeout_ms(), 100);
        assert_eq!(with(Some(2500)).network_reachability_timeout_ms(), 2500);
        assert_eq!(with(Some(99_999)).network_reachability_timeout_ms(), 10_000);
        // TOML から読める。
        let c: AppConfig = toml::from_str(
            "[network]
reachability_timeout_ms = 0
",
        )
        .unwrap();
        assert_eq!(c.network_reachability_timeout_ms(), 0);
    }
}
