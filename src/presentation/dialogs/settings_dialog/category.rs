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

pub(crate) mod executable_prefix;
pub mod panel_attention;
pub mod panel_bookmark;
pub mod panel_box;
pub mod panel_cloud;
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
pub const CATEGORIES: &[CategorySpec] = &[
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
    CategorySpec {
        id: "layout",
        i18n_key: "dialog-settings-category-layout",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_layout::create(hwnd, font, dpi, deps.config)
        }),
    },
    CategorySpec {
        id: "list",
        i18n_key: "dialog-settings-category-list",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_list::create(hwnd, font, dpi, deps.config)),
    },
    // プレビュー（#1471）。ファイル送り（#1408）・スライドショーの間隔（#2015）・自動読み込みの
    // 除外パターン。「表示」パネルに余白が無く除外の欄を足せないので、#1408 / #2015 と合わせて
    // 移した。
    CategorySpec {
        id: "preview",
        i18n_key: "dialog-settings-category-preview",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_preview::create(hwnd, font, dpi, deps.config)
        }),
    },
    // タブ（#1992）。タブを開くときと閉じたあとの既定をまとめる。「表示」の隣に置くのは、
    // 窓の見え方の次に来るのが「その中で何枚開くか」だから。**「表示」へ足せないのが直接の
    // 理由**でもある——#1992 の時点のあちらは 96dpi 換算の残り高さが 2px しか無く、行を 1 つも
    // 足せなかった（#1482 で余白ダブルクリックを「移動」へ移したので、今は 1 行ぶん空いている）。#1261 / #1712 の 2 件はここへ移してある。
    CategorySpec {
        id: "tab",
        i18n_key: "dialog-settings-category-tab",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_tab::create(hwnd, font, dpi, deps.config)),
    },
    // 移動（#1482）。カーソル・マウスによる移動の既定動作（端ループ・←→で親・ルートの
    // Backspace・余白のダブルクリック）。「タブ」の隣に置くのは、どれも「一覧のどこへ動くか」
    // の設定で、窓の見え方（「表示」）とは別の話題だから。「表示」は行の余地が乏しい。
    CategorySpec {
        id: "navigation",
        i18n_key: "dialog-settings-category-navigation",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_navigation::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 起動（#1472）。起動時にどこを開くか。「表示」の隣に置くのは、窓の見え方の次に来るのが
    // 「開いた瞬間どこに居るか」だから。「表示」パネルへ足さないのは、あちらが一覧・ペインの
    // 見せ方の設定で埋まっており、起動時の挙動は別の話題になるため。
    CategorySpec {
        id: "startup",
        i18n_key: "dialog-settings-category-startup",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_startup::create(hwnd, font, dpi, deps.config)
        }),
    },
    // パターンマーク（#1487）。`G` のドロップダウンへ並べる名前付きプリセットの登録先。
    // 「起動」の隣に置くのは、どちらも**一覧の見え方ではなく操作の下ごしらえ**だから。
    // 呼び出しは Omnibar 側にあり、ここは登録するだけの場所である。
    CategorySpec {
        id: "mark-presets",
        i18n_key: "dialog-settings-category-mark-presets",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_mark_presets::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 保存可能フィルター（#1451）。即時フィルター／検索の条件式に名前を付けて登録する場所。
    // 「パターンマーク」の隣に置くのは、どちらも「呼び出しは他画面・ここは登録だけ」という
    // 同じ形の名前付きプリセットだから。呼び出し側は「プリセットで絞り込み」ポップアップ・
    // Omnibar の `search-saved-filter`・`copy-filtered` / `move-filtered` / `delete-filtered`。
    CategorySpec {
        id: "saved-filters",
        i18n_key: "dialog-settings-category-saved-filters",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_saved_filters::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 常時非表示パターン（#1457）。全フォルダー共通で一覧とツリーから外す名前の登録先。
    // 「表示」パネルは最下端が 424/446 で満杯だったため（#2015 の時点。#1482 以降は 392）、複数行エディットを持つ
    // 独立カテゴリにした。「パターンマーク」の隣に置くのは、どちらもワイルドカードの表だから。
    CategorySpec {
        id: "global-hide",
        i18n_key: "dialog-settings-category-global-hide",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_global_hide::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ファイル操作（#1583 / #1486 / #1485）。「運ぶときに何を保つか」をまとめる場所。
    // 「表示」の隣に置くのは、一覧の見え方とは別の「運ぶときの既定」だから。
    //
    // **枝にしてあるのは高さが足りないから**（#1448 の「確認と自動化」と同じ理由）。パネル
    // 領域は 96dpi 換算で 446px で、アクセス権のコンボ 2 つ + 説明だけで 394px を使う。
    // 更新日時の保持（#1486）と比較の許容差（#1485）——どちらも説明が長い——は 1 枚に載らない。
    CategorySpec {
        id: "file-operations",
        i18n_key: "dialog-settings-category-file-operations",
        parent: Some("general"),
        make_panel: None,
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
    // どこまでを「同時刻」とみなすか。**同じ `[file_operations]` を触る 2 枚目**で、書き戻しは
    // どちらも clone-modify-write なので走査順に依存しない。
    CategorySpec {
        id: "file-operations-timestamps",
        i18n_key: "dialog-settings-category-file-operations-timestamps",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_timestamps::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 並列実行（#1475）。無関係な宛先どうしを並列に走らせるか。**同じ `[file_operations]` を
    // 触る 3 枚目**で clone-modify-write。
    CategorySpec {
        id: "file-operations-parallel",
        i18n_key: "dialog-settings-category-file-operations-parallel",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_parallel::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 検証（#1387）。コピー後に読み直して照合するかの既定。**同じ `[file_operations]` を
    // 触る 4 枚目**で clone-modify-write。
    CategorySpec {
        id: "file-operations-verify",
        i18n_key: "dialog-settings-category-file-operations-verify",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_verify::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 注意喚起（#2669）。ジョブ完了・入力待ちのときのタスクバー点滅と最小化の復元。**同じ
    // `[file_operations]` を触る 5 枚目**で clone-modify-write。
    CategorySpec {
        id: "file-operations-attention",
        i18n_key: "dialog-settings-category-file-operations-attention",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_attention::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 仮想ごみ箱（#1434 / #2715）。ごみ箱の無い保存先で削除した項目の保持日数と退避サイズの
    // 上限。**同じ `[file_operations]` を触る 6 枚目**で clone-modify-write。
    CategorySpec {
        id: "file-operations-virtual-trash",
        i18n_key: "dialog-settings-category-file-operations-virtual-trash",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_virtual_trash::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 確認と自動化（#1448 / #1484）。確認をどこで出す / 出さないか。「ファイル操作」の隣に
    // 置くのは、あちらが「運ぶときに何を保つか」で、こちらが「どこで手を止めるか」だから
    // ——同じ転送の話でも探しに行く場所が違う。
    //
    // **枝にしてあるのは高さが足りないから**。パネル領域は 96dpi 換算で 446px で、無人モード
    // だけで 378px を使う（en の説明が 8 行要る, #1448）。確認を増やす側（#1484）は
    // チェックボックス 4 個とコンボ 1 個で 250px 前後になり、1 枚には収まらない。
    // **同じ枝の下に並べる**ことで #1448 の「増やす設定と減らす設定が別の場所にあると、
    // 利用者はどちらか一方しか見つけられない」は保っている。
    CategorySpec {
        id: "confirm-automation",
        i18n_key: "dialog-settings-category-confirm-automation",
        parent: Some("general"),
        make_panel: None,
    },
    // 操作前の確認（#1484）。確認を**増やす**側。無人モードより前に置くのは、既定のまま
    // （確認する）の利用者がまず見るのがこちらだから。
    CategorySpec {
        id: "confirm-before",
        i18n_key: "dialog-settings-category-confirm-before",
        parent: Some("confirm-automation"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_confirm_before::create(hwnd, font, dpi, deps.config)
        }),
    },
    CategorySpec {
        id: "unmarked",
        i18n_key: "dialog-settings-category-unmarked",
        parent: Some("confirm-automation"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_unmarked::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 無人モード（#1448）。確認を**減らす**側。
    CategorySpec {
        id: "confirm-unattended",
        i18n_key: "dialog-settings-category-confirm-unattended",
        parent: Some("confirm-automation"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_unattended::create(hwnd, font, dpi, deps.config)
        }),
    },
    // エディター（#1490）・ビューアー（#855）・ユーザーコマンド（#867）はどれも「一般」の子。
    // エディターをビューアーの前に置くのは、`E` と `V` が同じ規約の兄弟だから——並べておけば
    // 「片方にしか無い設定」を探しに行かずに済む。
    CategorySpec {
        id: "editor",
        i18n_key: "dialog-settings-category-editor",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_editor::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 開くアプリ（#1358）。`X` / Enter の拡張子別振り分け。ビューアーの隣に置くのは、
    // 「どのアプリで開くか」を決める 3 つ（`E` / `V` / `X`）を並べるため。
    CategorySpec {
        id: "open",
        i18n_key: "dialog-settings-category-open",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_open::create(hwnd, font, dpi, deps.config)),
    },
    CategorySpec {
        id: "viewer",
        i18n_key: "dialog-settings-category-viewer",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_viewer::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 差分ツール（#1382）。「差分ツールで比較」の起動コマンド。開くアプリ系の並びの末尾に置く。
    CategorySpec {
        id: "diff",
        i18n_key: "dialog-settings-category-diff",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_diff::create(hwnd, font, dpi, deps.config)),
    },
    CategorySpec {
        id: "user-commands",
        i18n_key: "dialog-settings-category-user-commands",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_user_commands::create(hwnd, font, dpi, deps.config)
        }),
    },
    // キーバインド（#1409）。`[keybindings]` の確認と編集。ユーザーコマンドの隣に置くのは、
    // エイリアスを付けた登録がここでキーを持てるから（#1344）。ただし一覧はダイアログを開いた
    // 時点の登録から作るので、同じダイアログでエイリアスを付け足した・変えた登録は、一度 OK して
    // 開き直すまでここに出ない（`panel_keybindings.rs` 冒頭）。
    CategorySpec {
        id: "keybindings",
        i18n_key: "dialog-settings-category-keybindings",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_keybindings::create(hwnd, font, dpi, deps.config)
        }),
    },
    // 自動更新（#1375）。ディレクトリ監視の効き方（デバウンス窓・項目数閾値・除外パス）。
    // 一時停止はセッション限りなのでここには出さない（表示メニューから切り替える）。
    CategorySpec {
        id: "watch",
        i18n_key: "dialog-settings-category-watch",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_watch::create(hwnd, font, dpi, deps.config)),
    },
    // アイコン（#1374）。取得の速度と品質のトレードオフ（簡易モード・拡張子指定・タイムアウト）。
    CategorySpec {
        id: "icons",
        i18n_key: "dialog-settings-category-icons",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_icons::create(hwnd, font, dpi, deps.config)),
    },
    // migemo 対応インクリメンタルサーチ（#864）。辞書は同梱しないので、置き場所を指す
    // 設定と読み込み状態の表示がここに要る。
    CategorySpec {
        id: "migemo",
        i18n_key: "dialog-settings-category-migemo",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_migemo::create(hwnd, font, dpi, deps.config, deps.migemo)
        }),
    },
    // `search://` の外部索引（Everything, #651）。索引を使うかと、常駐しているかの表示。
    CategorySpec {
        id: "search",
        i18n_key: "dialog-settings-category-search",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_search::create(hwnd, font, dpi, deps.config)
        }),
    },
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
    CategorySpec {
        id: "bookmarks",
        i18n_key: "dialog-settings-category-bookmarks",
        parent: None,
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_bookmark::create(
                hwnd,
                font,
                dpi,
                deps.config,
                deps.registered_folder_manager.clone(),
            )
        }),
    },
    // クラウド（親）配下に「全般（有効/無効）」「Google Drive」「Box」の 3 ページを並べる。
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
    // 設定一式の書き出し / 読み込み（#1504）。値を編集するのではなくその場で実行する操作
    // なので、どの設定の子でもなくルート直下に置く。
    CategorySpec {
        id: "settings-transfer",
        i18n_key: "dialog-settings-category-settings-transfer",
        parent: None,
        make_panel: Some(|hwnd, font, dpi, _deps| panel_settings_transfer::create(hwnd, font, dpi)),
    },
];

/// `id` のカテゴリが子を持つか。ツリーの初期展開の判定に使う。
pub fn has_children(id: &str) -> bool {
    CATEGORIES.iter().any(|c| c.parent == Some(id))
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
}
