//! 設定ダイアログのカテゴリ定義（#791）と、各カテゴリの右ペインパネル（`category/panel_*.rs`）。
//!
//! 左ペインのツリー構造・右ペインのパネル生成・パネル index（ツリーノードの `lParam`）を
//! [`CATEGORIES`] 1 箇所から導出する。ツリー挿入・親子配線・展開・パネル `Vec` の構築は
//! `settings_dialog.rs` の共通走査が行う。
//!
//! 以前はカテゴリ数（`PANEL_COUNT`）・i18n キー表（`CATEGORY_KEYS`）・ツリーノードの手書き挿入・
//! パネル `Vec` の 4 箇所へ index を散らしており、非連続な index と親子関係を手で合わせる必要が
//! あった。設計は `application::navigator::scheme_registry` の記述子テーブルに倣う。
//!
//! # カテゴリを足すとき
//!
//! 1. `settings_dialog/category/panel_xxx.rs` を作る（[`SettingsPanel`] 実装 + `create`）。
//! 2. **このファイル**へ `pub mod panel_xxx;` と [`CATEGORIES`] のエントリを 1 つずつ足す。
//!    置き場所は既存のグループの下（ルート直下にパネルを置かない・3 段目を作らない。
//!    [`CATEGORIES`] の「形と並び」）。
//!
//! パネルの `pub mod` 宣言をここに置き、パネル本体を `category/` 配下に置いているのは、
//! **カテゴリ登録で編集するファイルをこの 1 本に閉じる**ため（#1315）。以前は宣言が
//! `settings_dialog.rs` にあり、登録が 2 ファイルに跨っていた。パネルを持たないグルーピング用
//! カテゴリなら [`CATEGORIES`] のエントリだけで済む。
//!
//! **ツリー上の位置・パネル index・展開・`write_to_config` の走査順は [`CATEGORIES`] だけで決まる**
//! ——これらは以前は複数箇所へ手書きされ、食い違っても**コンパイルは通ってしまう**（ツリーの
//! ノードが別のパネルを開く等）のが #791 の解消対象だった。

use std::sync::Arc;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::config::AppConfig;

use super::panel::SettingsPanel;

pub mod config_catalog;
pub(crate) mod executable_prefix;
pub mod panel_attention;
pub mod panel_bookmark;
pub mod panel_box;
pub mod panel_cloud;
pub mod panel_command_bar;
pub mod panel_config_list;
pub mod panel_confirm_before;
pub mod panel_diff;
pub mod panel_editor;
pub mod panel_file_operations;
pub mod panel_font;
pub mod panel_global_hide;
pub mod panel_google_drive;
pub mod panel_icons;
pub mod panel_keybindings;
pub mod panel_language;
pub mod panel_layout;
pub mod panel_list;
pub mod panel_mark_presets;
pub mod panel_migemo;
pub mod panel_navigation;
pub mod panel_open;
pub mod panel_parallel;
pub mod panel_preview;
pub mod panel_saved_filters;
pub mod panel_search;
pub mod panel_settings_transfer;
pub mod panel_startup;
pub mod panel_tab;
pub mod panel_theme;
pub mod panel_timestamps;
pub mod panel_unattended;
pub mod panel_unmarked;
pub mod panel_user_commands;
pub mod panel_verify;
pub mod panel_viewer;
pub mod panel_virtual_trash;
pub mod panel_watch;

/// パネル生成が必要とする依存一式。
///
/// パネルごとに必要なものが違う（多くは `config` だけ、登録フォルダーは `RegisteredFolderManager`）
/// ため、[`MakePanel`] の署名を 1 本に保つ受け皿としてまとめて渡す。
pub struct PanelDeps<'a> {
    pub config: &'a AppConfig,
    pub registered_folder_manager: &'a Arc<RegisteredFolderManager>,
    /// migemo 辞書の読み込み状態（#864）。パネルが「設定したのに効いていない」を出すために使う。
    /// 辞書はここで読まない——パネルは UI スレッドで作られるため（読み込みは背景スレッド）。
    pub migemo: &'a crate::presentation::windows::window_state::MigemoState,
}

/// カテゴリのパネルを生成する関数。引数は (コンテナ HWND, フォント, DPI, 依存)。
pub type MakePanel = fn(HWND, HFONT, u32, &PanelDeps<'_>) -> anyhow::Result<Box<dyn SettingsPanel>>;

/// 設定ダイアログのカテゴリ 1 件。[`CATEGORIES`] の要素。
pub struct CategorySpec {
    /// 親参照に使う安定キー。i18n キーとは独立（表示名の変更で親子配線が壊れないように）。
    pub id: &'static str,
    /// ツリー表示名の i18n キー。`fl!` はリテラル必須なので解決は `i18n::tr` で行う。
    pub i18n_key: &'static str,
    /// 親カテゴリの [`id`](Self::id)。`None` はルート直下。
    /// 親は**自身より前**に定義すること（ツリー挿入が 1 パスで親 `HTREEITEM` を解決するため。
    /// `parent_ids_exist_and_precede_children` が保証する）。
    pub parent: Option<&'static str>,
    /// 右ペインのパネル生成。`None` はコントロールを持たないグルーピング用の親カテゴリで、
    /// `EmptyPanel`（show/hide の受け皿）になる。
    pub make_panel: Option<MakePanel>,
}

/// 設定ダイアログの全カテゴリ。**唯一の定義ソース**。
///
/// 並び順がそのまま「ツリーの表示順」であり「パネル index（ツリーノードの `lParam`）」であり
/// 「OK 時の `write_to_config` の走査順」でもある。走査順に意味を持たせないため、同じ config
/// セクションを触るパネルは clone-modify-write する規約になっている
/// （[`SettingsPanel::write_to_config`] のドキュメント参照）。
///
/// # 形と並び（#2588 の案を #2589 で実装）
///
/// - **ルート直下はパネルを持たないグループだけ**、深さは「グループ › リーフ」の 2 段に固定する
///   （`the_tree_is_groups_then_leaves` が縛る）。
/// - グループは意味で切り、リーフ 1 枚＝1 つの話題。粒度は項目数でなく話題でそろえる——パネル
///   領域は 96dpi 換算で 446px しか無く、説明の長い項目は 1〜2 個で 1 枚を使い切るため。
/// - 並びは Windows のオプションダイアログの慣習（先頭が「全般」、次が「表示」）のあと、
///   メニューバーの順（ディレクトリ → ネットワーク → 編集 → ツール → 設定）に沿う。メニューに
///   無い話題（外観・フィルター・検索）は意味の近い「表示」の直後に置く。
/// - 項目は話題の場所に置く。かつて余白の都合で別のパネルへ逃がしていた 4 項目
///   （フォルダーバー・ドライブ切替の記憶・絞り込み中の「上へ」・マークしていないときの動き）は
///   #2589 で話題の場所へ戻した。config のキーはどれも変えていない。
pub const CATEGORIES: &[CategorySpec] = &[
    // ── 全般 ────────────────────────────────────────────────
    CategorySpec {
        id: "general",
        i18n_key: "dialog-settings-category-general",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "language",
        i18n_key: "dialog-settings-category-language",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_language::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 起動（#1472）。起動時にどこを開くか・サインイン時の起動・常駐。
    CategorySpec {
        id: "startup",
        i18n_key: "dialog-settings-category-startup",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_startup::create(hwnd, font, dpi, deps.config)
        }),
    },
    // バックアップ（#1504。設定一式の書き出し / 読み込み）。値を編集するのではなくその場で
    // 実行する操作だが、ルート直下にパネルを置かない規則に合わせて「全般」の末尾に置く。
    CategorySpec {
        id: "settings-transfer",
        i18n_key: "dialog-settings-category-settings-transfer",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, _deps| panel_settings_transfer::create(hwnd, font, dpi)),
    },
    // ── 表示（表示メニューの「画面の組み立て」と「一覧の見え方」） ─────────
    CategorySpec {
        id: "view",
        i18n_key: "dialog-settings-category-view",
        parent: None,
        make_panel: None,
    },
    // レイアウト（#2589）。2 画面・ツリー・ツールバー・ステータスバー・フォルダーバー。
    CategorySpec {
        id: "layout",
        i18n_key: "dialog-settings-category-layout",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_layout::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 一覧（#2589）。減光・1 行おきの色・自然順・列幅の自動調整 / 自動非表示。
    CategorySpec {
        id: "list",
        i18n_key: "dialog-settings-category-list",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_list::create(hwnd, font, dpi, deps.config)),
    },
    // アイコン（#1374）。取得の速度と品質のトレードオフ（簡易モード・拡張子指定・タイムアウト）。
    CategorySpec {
        id: "icons",
        i18n_key: "dialog-settings-category-icons",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_icons::create(hwnd, font, dpi, deps.config)),
    },
    // プレビュー（#1471）。ファイル送り（#1408）・スライドショーの間隔（#2015）・自動読み込みの
    // 除外パターン。
    CategorySpec {
        id: "preview",
        i18n_key: "dialog-settings-category-preview",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_preview::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 自動更新（#1375）。ディレクトリ監視の効き方（デバウンス窓・項目数閾値・除外パス）。
    // 一時停止はセッション限りなのでここには出さない（表示メニューから切り替える）。
    CategorySpec {
        id: "watch",
        i18n_key: "dialog-settings-category-watch",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_watch::create(hwnd, font, dpi, deps.config)),
    },
    // ── 外観 ────────────────────────────────────────────────
    CategorySpec {
        id: "appearance",
        i18n_key: "dialog-settings-category-appearance",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "theme",
        i18n_key: "dialog-settings-category-theme",
        parent: Some("appearance"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_theme::create(hwnd, font, dpi, deps.config)),
    },
    CategorySpec {
        id: "font",
        i18n_key: "dialog-settings-category-font",
        parent: Some("appearance"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_font::create(hwnd, font, dpi, deps.config)),
    },
    // ── フィルター（何を出すか。「どう見せるか」の表示とは別の意味） ─────────
    CategorySpec {
        id: "filter",
        i18n_key: "dialog-settings-category-filter",
        parent: None,
        make_panel: None,
    },
    // 常時非表示パターン（#1457）。全フォルダー共通で一覧とツリーから外す名前の登録先。
    CategorySpec {
        id: "global-hide",
        i18n_key: "dialog-settings-category-global-hide",
        parent: Some("filter"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_global_hide::create(hwnd, font, dpi, deps.config)
        }),
    },
    // フィルターのプリセット（#1451）。即時フィルター／検索の条件式に名前を付けて登録する場所。
    // 呼び出し側は「プリセットで絞り込み」ポップアップ・Omnibar の `search-saved-filter`・
    // `copy-filtered` / `move-filtered` / `delete-filtered`。
    CategorySpec {
        id: "saved-filters",
        i18n_key: "dialog-settings-category-saved-filters",
        parent: Some("filter"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_saved_filters::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── 検索 ────────────────────────────────────────────────
    CategorySpec {
        id: "find",
        i18n_key: "dialog-settings-category-find",
        parent: None,
        make_panel: None,
    },
    // migemo 対応インクリメンタルサーチ（#864）。辞書は同梱しないので、置き場所を指す
    // 設定と読み込み状態の表示がここに要る。
    CategorySpec {
        id: "migemo",
        i18n_key: "dialog-settings-category-migemo",
        parent: Some("find"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_migemo::create(hwnd, font, dpi, deps.config, deps.migemo)
        }),
    },
    // 索引（`search://` の外部索引 Everything, #651）。索引を使うかと、常駐しているかの表示。
    CategorySpec {
        id: "search",
        i18n_key: "dialog-settings-category-search",
        parent: Some("find"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_search::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── 移動（ディレクトリ メニュー） ─────────────────────────────
    CategorySpec {
        id: "movement",
        i18n_key: "dialog-settings-category-movement",
        parent: None,
        make_panel: None,
    },
    // カーソル（#1482）。カーソル・マウスによる移動の既定動作（端ループ・←→で親・ルートの
    // Backspace・余白のダブルクリック）と、ドライブ切替の記憶・絞り込み中の「上へ」。
    CategorySpec {
        id: "navigation",
        i18n_key: "dialog-settings-category-navigation",
        parent: Some("movement"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_navigation::create(hwnd, font, dpi, deps.config)
        }),
    },
    // タブ（#1992）。タブを開くときと閉じたあとの既定。
    CategorySpec {
        id: "tab",
        i18n_key: "dialog-settings-category-tab",
        parent: Some("movement"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_tab::create(hwnd, font, dpi, deps.config)),
    },
    CategorySpec {
        id: "bookmarks",
        i18n_key: "dialog-settings-category-bookmarks",
        parent: Some("movement"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_bookmark::create(hwnd, font, dpi, deps.registered_folder_manager.clone())
        }),
    },
    // ── ネットワーク（ネットワーク メニュー: サインイン・クラウドの管理） ──────────
    //
    // 「サービス」（有効/無効）を Google Drive / Box より前に置く。どちらも同じセクションを
    // clone-modify-write するので走査順には依存しない（`panel_cloud.rs` 冒頭）。
    CategorySpec {
        id: "cloud",
        i18n_key: "dialog-settings-category-cloud",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "cloud-general",
        i18n_key: "dialog-settings-category-cloud-general",
        parent: Some("cloud"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_cloud::create(hwnd, font, dpi, deps.config)),
    },
    CategorySpec {
        id: "google-drive",
        i18n_key: "dialog-settings-category-google-drive",
        parent: Some("cloud"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_google_drive::create(hwnd, font, dpi, deps.config)
        }),
    },
    CategorySpec {
        id: "box",
        i18n_key: "dialog-settings-category-box",
        parent: Some("cloud"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_box::create(hwnd, font, dpi, deps.config)),
    },
    // ── マーク（編集 メニュー: パターンでマーク・プリセット） ─────────────
    CategorySpec {
        id: "mark",
        i18n_key: "dialog-settings-category-mark",
        parent: None,
        make_panel: None,
    },
    // パターンマークのプリセット（#1487）。`G` のドロップダウンへ並べる名前付きプリセットの
    // 登録先。呼び出しは Omnibar 側にあり、ここは登録するだけの場所である。
    CategorySpec {
        id: "mark-presets",
        i18n_key: "dialog-settings-category-mark-presets",
        parent: Some("mark"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_mark_presets::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 未マーク時（#1484 の一部を #2589 で分離）。マークを付けずに操作キーを押したときの動き。
    // 確認ではなくマークの話題なので「確認 › 操作前」から移した。`[confirmations]` を
    // 操作前パネルと一緒に書くが、どちらも clone-modify-write。
    CategorySpec {
        id: "unmarked",
        i18n_key: "dialog-settings-category-unmarked",
        parent: Some("mark"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_unmarked::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── ファイル操作（ファイルへの作用: 運ぶときに何を保つか） ──────────────
    //
    // 以下 4 枚と「ジョブ」の 2 枚は同じ `[file_operations]` を触る。書き戻しはどれも
    // clone-modify-write なので走査順に依存しない。
    CategorySpec {
        id: "file-operations",
        i18n_key: "dialog-settings-category-file-operations",
        parent: None,
        make_panel: None,
    },
    // 検証（#1387）。コピー後に読み直して照合するかの既定。
    CategorySpec {
        id: "file-operations-verify",
        i18n_key: "dialog-settings-category-file-operations-verify",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_verify::create(hwnd, font, dpi, deps.config)
        }),
    },
    // アクセス権（#1583）。コピー / 移動先の ACL をどう扱うか。
    CategorySpec {
        id: "file-operations-acl",
        i18n_key: "dialog-settings-category-file-operations-acl",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_file_operations::create(hwnd, font, dpi, deps.config)
        }),
    },
    // タイムスタンプ（#1486 / #1485）。運んだフォルダーの更新日時を保つか・更新日時の比較で
    // どこまでを「同時刻」とみなすか。
    CategorySpec {
        id: "file-operations-timestamps",
        i18n_key: "dialog-settings-category-file-operations-timestamps",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_timestamps::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 仮想ごみ箱（#1434 / #2715）。ごみ箱の無い保存先で削除した項目の保持日数と退避サイズの
    // 上限。
    CategorySpec {
        id: "file-operations-virtual-trash",
        i18n_key: "dialog-settings-category-file-operations-virtual-trash",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_virtual_trash::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── 確認（途中で手を止めるか。ファイル操作の直後） ────────────────────
    //
    // 確認を**増やす**側（操作前, #1484）と**減らす**側（無人モード, #1448）を同じグループに
    // 隣り合わせて置く——#1448 の「増やす設定と減らす設定が別の場所にあると、利用者はどちらか
    // 一方しか見つけられない」。1 枚に収めないのは高さが足りないから（無人モードだけで 378px）。
    CategorySpec {
        id: "confirm-automation",
        i18n_key: "dialog-settings-category-confirm-automation",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "confirm-before",
        i18n_key: "dialog-settings-category-confirm-before",
        parent: Some("confirm-automation"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_confirm_before::create(hwnd, font, dpi, deps.config)
        }),
    },
    CategorySpec {
        id: "confirm-unattended",
        i18n_key: "dialog-settings-category-confirm-unattended",
        parent: Some("confirm-automation"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_unattended::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── ジョブ（ジョブの走り方。ジョブ一覧はツールメニューだが、ファイル操作と意味が続く） ──
    CategorySpec {
        id: "jobs",
        i18n_key: "dialog-settings-category-jobs",
        parent: None,
        make_panel: None,
    },
    // 並列実行（#1475）。無関係な宛先どうしを並列に走らせるか。
    CategorySpec {
        id: "file-operations-parallel",
        i18n_key: "dialog-settings-category-file-operations-parallel",
        parent: Some("jobs"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_parallel::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 注意喚起（#2669）。ジョブ完了・入力待ちのときのタスクバー点滅と最小化の復元。
    CategorySpec {
        id: "file-operations-attention",
        i18n_key: "dialog-settings-category-file-operations-attention",
        parent: Some("jobs"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_attention::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── 外部アプリ（ツール メニュー: 外部プログラムを登録して起動する） ──────────
    CategorySpec {
        id: "external-apps",
        i18n_key: "dialog-settings-category-external-apps",
        parent: None,
        make_panel: None,
    },
    // 開くアプリ（#1358）。`X` / Enter の拡張子別振り分け。エディター（`E`）・ビューアー（`V`）と
    // 「どのアプリで開くか」を決める 3 つを並べる。
    CategorySpec {
        id: "open",
        i18n_key: "dialog-settings-category-open",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_open::create(hwnd, font, dpi, deps.config)),
    },
    // エディター（#1490）をビューアー（#855）の前に置くのは、`E` と `V` が同じ規約の兄弟だから
    // ——並べておけば「片方にしか無い設定」を探しに行かずに済む。
    CategorySpec {
        id: "editor",
        i18n_key: "dialog-settings-category-editor",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_editor::create(hwnd, font, dpi, deps.config)
        }),
    },
    CategorySpec {
        id: "viewer",
        i18n_key: "dialog-settings-category-viewer",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_viewer::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 差分ツール（#1382）。「差分ツールで比較」の起動コマンド。
    CategorySpec {
        id: "diff",
        i18n_key: "dialog-settings-category-diff",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_diff::create(hwnd, font, dpi, deps.config)),
    },
    // ユーザーコマンド（#867）。エイリアスでキーを持てる（#1344）が、それはキーバインド側から
    // 引く関係なので、配置は「外部プログラムを登録して起動する」意味のこちらに置く。
    CategorySpec {
        id: "user-commands",
        i18n_key: "dialog-settings-category-user-commands",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_user_commands::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── カスタマイズ（設定 メニュー） ──────────────────────────────
    CategorySpec {
        id: "customize",
        i18n_key: "dialog-settings-category-customize",
        parent: None,
        make_panel: None,
    },
    // キーバインド（#1409）。`[keybindings]` の確認と編集。一覧はダイアログを開いた時点の
    // 登録から作るので、同じダイアログでユーザーコマンドへエイリアスを付け足した・変えた登録は、
    // 一度 OK して開き直すまでここに出ない（`panel_keybindings.rs` 冒頭）。
    CategorySpec {
        id: "keybindings",
        i18n_key: "dialog-settings-category-keybindings",
        parent: Some("customize"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_keybindings::create(hwnd, font, dpi, deps.config)
        }),
    },
    // コマンドバー（#2605）。`[command_bar]`（#2604）の並びの編集。帯の見た目の話だが、
    // キーバインドと同じく「コマンドをどこから呼べるようにするか」を決める場所なのでここに置く。
    CategorySpec {
        id: "command-bar",
        i18n_key: "dialog-settings-category-command-bar",
        parent: Some("customize"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_command_bar::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── 詳細設定（#2809。#2588 の案で末尾は「詳細設定」） ─────────────────
    //
    // 専用パネルの無い config のキーを 1 つずつ編集する about:config 風の一覧。専用パネルの
    // あるキーは読み取り専用で、［パネルを開く］から専用パネルへ飛ぶ。ほかの全パネルの
    // 受け皿なので、末尾に置く。専用パネルのキーは書かないので走査順には依存しない。
    CategorySpec {
        id: "advanced",
        i18n_key: "dialog-settings-category-advanced",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "config-list",
        i18n_key: "dialog-settings-category-config-list",
        parent: Some("advanced"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_config_list::create(hwnd, font, dpi, deps.config)
        }),
    },
];

/// `id` のカテゴリが子を持つか。グループが行き止まりでないことの検査にだけ使う。
#[cfg(test)]
fn has_children(id: &str) -> bool {
    CATEGORIES.iter().any(|c| c.parent == Some(id))
}

/// `index` のノードが属するルートグループの index（ルート自身なら `index`）。
///
/// ツリーは「選択中のグループだけ展開」する（#2589）。全部を開くと 14 グループ・38 リーフで
/// 52 行になり、高さ ~446px のツリーに収まらない。選択が変わるたびにこの関数でルートを引き、
/// それ以外のルートを畳む。範囲外の `index` はそのまま返す。
pub fn root_of(index: usize) -> usize {
    let mut current = index;
    while let Some(parent) = CATEGORIES.get(current).and_then(|c| c.parent) {
        match CATEGORIES.iter().position(|c| c.id == parent) {
            Some(pos) => current = pos,
            None => break,
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ロケールごとの (言語名, ftl 全文)。`include_str!` はこのソースからの相対パスで
    /// コンパイル時に解決される。
    fn catalogs() -> [(&'static str, &'static str); 2] {
        [
            (
                "ja",
                include_str!("../../../../assets/i18n/ja/nextfiler.ftl"),
            ),
            (
                "en",
                include_str!("../../../../assets/i18n/en/nextfiler.ftl"),
            ),
        ]
    }

    fn ftl_has_key(src: &str, key: &str) -> bool {
        src.lines()
            .any(|l| l.strip_prefix(key).is_some_and(|r| r.starts_with(" = ")))
    }

    /// 親 `id` が実在し、かつ**自分より前**に定義されている。
    ///
    /// ツリー挿入は先頭から 1 パスで走り、親の `HTREEITEM` を既出のものから引く。前方参照が
    /// あると親が未挿入のまま `TVI_ROOT` 扱いになり、階層が静かに崩れる。この規則は循環参照も
    /// 同時に排除する。
    #[test]
    fn parent_ids_exist_and_precede_children() {
        for (i, c) in CATEGORIES.iter().enumerate() {
            let Some(parent) = c.parent else { continue };
            let pos = CATEGORIES.iter().position(|p| p.id == parent);
            let pos = pos.unwrap_or_else(|| panic!("'{}' の親 '{parent}' が存在しない", c.id));
            assert!(
                pos < i,
                "'{}' の親 '{parent}' が後ろに定義されている（前方参照は階層が崩れる）",
                c.id
            );
        }
    }

    /// `id` と i18n キーはどちらも一意。
    ///
    /// `id` が重複すると親参照がどちらを指すか不定になり、i18n キーの重複は
    /// ツリーに同名ノードが並ぶ（＝どちらかのカテゴリが実質到達不能）。
    #[test]
    fn ids_and_i18n_keys_are_unique() {
        for (i, c) in CATEGORIES.iter().enumerate() {
            for other in &CATEGORIES[i + 1..] {
                assert_ne!(c.id, other.id, "id '{}' が重複している", c.id);
                assert_ne!(
                    c.i18n_key, other.i18n_key,
                    "i18n キー '{}' が重複している",
                    c.i18n_key
                );
            }
        }
    }

    /// 全カテゴリの i18n キーが ja / en 両方に実在する。
    ///
    /// 欠けても `tr` はエラーを返さないのでビルドもテストも通り、**画面にだけ**
    /// `No localization for id: "..."` というノード名が出る（#1288 と同じ失敗形）。
    #[test]
    fn category_keys_exist_in_both_catalogs() {
        for c in CATEGORIES {
            assert!(
                c.i18n_key.starts_with("dialog-settings-category-"),
                "'{}' の i18n キー '{}' は dialog-settings-category-* にする",
                c.id,
                c.i18n_key
            );
            for (lang, src) in catalogs() {
                assert!(
                    ftl_has_key(src, c.i18n_key),
                    "i18n キー '{}'（id={}）が {lang} カタログに無い。tr() は失敗しないので、\
                     ツリーに 'No localization for id: \"{}\"' がそのまま出る",
                    c.i18n_key,
                    c.id,
                    c.i18n_key
                );
            }
        }
    }

    /// 矢印キーの巡回がパネルの外へ出ない（#1697）。
    ///
    /// `WS_EX_CONTROLPARENT`（#1681）を付けて以降、ダイアログマネージャーはパネルの子を
    /// **ダイアログの子と地続きの並び**として扱う。群は次に `WS_GROUP` を持つコントロールまで
    /// 伸びるので、境界が無いとコンテナを越えて OK / キャンセル / カテゴリツリーへ抜ける
    /// （Issue の実測: 登録フォルダーの「追加」から下矢印 6 回で ツリーまで到達した）。
    ///
    /// 測るのは `IsDialogMessageW` が矢印キーで使うのと同じ `GetNextDlgGroupItem`。
    /// **どのパネルかを名指ししない**——`CATEGORIES` を引くので、後から足したパネルも
    /// そのまま対象になる。ラベルや説明文（STATIC）も群の一員なので一緒に測る
    /// （`GetNextDlgGroupItem` は Tab の `GetNextDlgTabItem` と違って `WS_TABSTOP` を見ない）。
    #[test]
    fn the_arrow_key_cycle_never_leaves_a_panel() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use crate::presentation::windows::window_state::MigemoState;

        let config = AppConfig::default();
        let manager = Arc::new(RegisteredFolderManager::new());
        let migemo = MigemoState::default();
        let deps = PanelDeps {
            config: &config,
            registered_folder_manager: &manager,
            migemo: &migemo,
        };

        for category in CATEGORIES {
            let Some(make_panel) = category.make_panel else {
                continue;
            };
            let host = PanelHost::visible();
            make_panel(host.container(), HFONT::default(), 96, &deps)
                .unwrap_or_else(|e| panic!("'{}' のパネルを作れない: {e}", category.id));

            let controls = host.controls();
            assert!(
                !controls.is_empty(),
                "'{}' のパネルにコントロールが 1 つも無い",
                category.id
            );
            for (index, control) in controls.iter().enumerate() {
                for (arrow, next) in [
                    ("下", host.next_group_item(*control)),
                    ("上", host.previous_group_item(*control)),
                ] {
                    assert!(
                        host.is_inside_panel(next),
                        "'{}' の {index} 番目のコントロールから{arrow}矢印でパネルの外へ出る\
                         （OK / キャンセル / カテゴリツリーへ抜ける）",
                        category.id
                    );
                }
            }
        }
    }

    /// パネルを持たないカテゴリ（`EmptyPanel`）は必ず子を持つ。
    ///
    /// 子の無い `make_panel: None` は「クリックしても何も出ない行き止まりノード」になる。
    #[test]
    fn grouping_categories_have_children() {
        for c in CATEGORIES {
            if c.make_panel.is_none() {
                assert!(
                    has_children(c.id),
                    "'{}' はパネルも子も持たない（クリックしても空のまま）",
                    c.id
                );
            }
        }
    }

    /// ルート直下はパネルを持たないグループだけで、リーフはその 1 段下にしか無い（#2589）。
    ///
    /// ルートにパネルを置くと「全般」以外の受け皿が再びでき、3 段目を作ると初期展開
    /// （選択中のグループだけ開く）で孫が見えなくなる。
    #[test]
    fn the_tree_is_groups_then_leaves() {
        for c in CATEGORIES {
            match c.parent {
                None => assert!(
                    c.make_panel.is_none(),
                    "'{}' はルート直下なのにパネルを持つ（ルートはグループだけ）",
                    c.id
                ),
                Some(parent) => {
                    let parent = CATEGORIES
                        .iter()
                        .find(|p| p.id == parent)
                        .expect("親の実在は parent_ids_exist_and_precede_children が見る");
                    assert!(
                        parent.parent.is_none(),
                        "'{}' は 3 段目にある（親 '{}' もリーフ）",
                        c.id,
                        parent.id
                    );
                    assert!(
                        c.make_panel.is_some(),
                        "'{}' は 2 段目なのにパネルが無い",
                        c.id
                    );
                }
            }
        }
    }

    /// ツリーの形と並びが #2588 で承認した案（#2589 の正典）のとおり。
    ///
    /// 並び順はパネル index でもあるので、入れ替えは実機の検証項目まで動かす。正典を変えるなら
    /// Issue で合意してからこの表を直すこと。
    #[test]
    fn the_tree_matches_the_approved_layout() {
        let expected: &[(&str, &[&str])] = &[
            ("general", &["language", "startup", "settings-transfer"]),
            ("view", &["layout", "list", "icons", "preview", "watch"]),
            ("appearance", &["theme", "font"]),
            ("filter", &["global-hide", "saved-filters"]),
            ("find", &["migemo", "search"]),
            ("movement", &["navigation", "tab", "bookmarks"]),
            ("cloud", &["cloud-general", "google-drive", "box"]),
            ("mark", &["mark-presets", "unmarked"]),
            (
                "file-operations",
                &[
                    "file-operations-verify",
                    "file-operations-acl",
                    "file-operations-timestamps",
                    "file-operations-virtual-trash",
                ],
            ),
            (
                "confirm-automation",
                &["confirm-before", "confirm-unattended"],
            ),
            (
                "jobs",
                &["file-operations-parallel", "file-operations-attention"],
            ),
            (
                "external-apps",
                &["open", "editor", "viewer", "diff", "user-commands"],
            ),
            ("customize", &["keybindings", "command-bar"]),
            ("advanced", &["config-list"]),
        ];
        let actual: Vec<(&str, Option<&str>)> =
            CATEGORIES.iter().map(|c| (c.id, c.parent)).collect();
        let wanted: Vec<(&str, Option<&str>)> = expected
            .iter()
            .flat_map(|(group, leaves)| {
                std::iter::once((*group, None))
                    .chain(leaves.iter().map(|leaf| (*leaf, Some(*group))))
            })
            .collect();
        assert_eq!(actual, wanted);
    }

    /// 展開の判定: リーフはそのグループへ、グループは自分自身へ解ける（#2589）。
    ///
    /// 取り違えると、リーフを選んだときにそのグループが畳まれて選択行がツリーから消える。
    #[test]
    fn root_of_returns_the_top_level_group() {
        for (i, c) in CATEGORIES.iter().enumerate() {
            let root = root_of(i);
            assert!(
                CATEGORIES[root].parent.is_none(),
                "'{}' のルートがルートでない",
                c.id
            );
            match c.parent {
                None => assert_eq!(root, i, "グループ '{}' は自分自身へ解ける", c.id),
                Some(parent) => assert_eq!(CATEGORIES[root].id, parent, "'{}'", c.id),
            }
        }
        assert_eq!(
            root_of(CATEGORIES.len()),
            CATEGORIES.len(),
            "範囲外はそのまま"
        );
    }
}
