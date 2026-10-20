use crate::presentation::components::menu;
use crate::presentation::dialogs::settings_dialog::SettingsDialog;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, PopupMenuKind, post_app_message,
};
use crate::presentation::windows::window_state::popup_host;
use crate::presentation::windows::window_state::{NavigationController, ViewSettingsController};
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct ViewHandler;

dispatch_commands! {
    /// 表示（ペイン構成 / 列 / プレビュー）と設定・ヘルプ。
    ViewHandler(window, state, id_val);

    menu::IDM_SETTINGS_OPEN => {
        // 開くのは投函してから（#1940）。この腕は `&mut WindowState` を握っている最中で、
        // ダイアログのモーダルループはその借用と重なる。以降のダイアログも同じ。
        Self::post_modal(window, ModalDialogKind::Settings);
    }

    menu::IDM_SETTINGS_EXPORT => {
        // 設定一式の書き出し（#1504）。設定ダイアログのパネルと同じ流れを共有する。
        //
        // **開くのは投函してから**（#1957）。`IFileSaveDialog::Show` も OS の中で投函済みの
        // `AppMessage` を同じスレッドの `wnd_proc` へ配送するので、この腕が握っている
        // `&mut WindowState` と重なる（すぐ上の `IDM_SETTINGS_OPEN` と同じ理由）。
        Self::post_modal(window, ModalDialogKind::SettingsExport);
    }

    menu::IDM_SETTINGS_IMPORT => {
        // 設定一式の読み込み（#1504）。反映は読み込みが済んでから投函する
        // （`settings_transfer::run_import` の doc 参照）。開くこと自体も投函する（#1957）。
        Self::post_modal(window, ModalDialogKind::SettingsImport);
    }

    menu::IDM_HELP_SHORTCUTS => {
        // キーボードショートカット一覧（#906、`F1` / ヘルプメニュー / コマンドパレット）。
        // 中身は束縛テーブルとコマンドレジストリから毎回組み立てるので、開くたびに
        // 現在の割当（`config.toml` の `[keybindings]` 込み）が出る。
        Self::post_modal(window, ModalDialogKind::ShortcutHelp);
    }

    menu::IDM_TOOLS_NOTIFICATIONS => {
        // 通知履歴（#1411、ツールメニュー / コマンドパレット）。
        //
        // **ここでは開かず投函する**（#1725 と同じ理由）。`dispatch_commands!` は
        // `&mut WindowState` を各ハンドラーへ渡すので、この中でダイアログのモーダルループを
        // 回すと、再入した `wnd_proc` が `GWLP_USERDATA` から作る `&mut WindowState` と
        // 重なる。**行を値へ写しても外側の可変参照は生きたまま**なので、写しでは閉じない。
        // 投函すればコマンドの処理が終わってから開く＝そのときは借用が 1 つも生きていない。
        Self::post_modal(window, ModalDialogKind::NotificationHistory);
    }

    menu::IDM_TOOLS_OPERATION_LOG => {
        // 操作ログ（#1449、ツールメニュー / コマンドパレット）。開かず投函する理由は
        // すぐ上の `IDM_TOOLS_NOTIFICATIONS` と同じ（モーダルループを借用の内側で回さない）。
        //
        // **記録は書き込みスレッドで読み、読み終えてから投函する。** UI スレッドで読むと
        // exe が SMB 上にあるとき・保持件数が大きいときに主窓が止まる。待ち行列に積まれた
        // 直前の完了も先に書かれてから読まれるので、終わったばかりの操作も載る。
        let target = window.0 as isize;
        crate::infrastructure::operation_log_repository::OperationLogWriter::global().snapshot_with(
            Box::new(move |entries| {
                post_app_message(
                    HWND(target as *mut _),
                    AppMessage::ShowModalDialog(ModalDialogKind::OperationLog { entries }),
                );
            }),
        );
    }

    menu::IDM_TOOLS_JOB_LIST => {
        // ジョブ一覧（#2019、ツールメニュー / コマンドパレット）。
        //
        // **ここでは開かず投函する**（すぐ上の `IDM_TOOLS_NOTIFICATIONS` と同じ理由）。
        // 一覧はモードレスなので開くだけなら借用は重ならないが、開く経路を 1 本に揃えて
        // おかないと、この腕が握っている `&mut WindowState` の中に「窓を作る副作用」が
        // 残る。投函すればコマンドの処理が終わってから開く。
        post_app_message(window, AppMessage::ShowJobList);
    }

    menu::IDM_HELP_ABOUT => {
        // バージョン情報（#1183、メニュー専用）。id 定義・メニューバー掲載・コマンド
        // レジストリ登録はあったのに、ここが無かったので押しても何も起きなかった。
        // 同じ抜けは `every_command_id_reaches_a_handler`（#1197）が見張る。
        Self::post_modal(window, ModalDialogKind::About);
    }

    menu::IDM_VIEW_REFRESH => {
        let _ = NavigationController::refresh_active_pane(state, None);
    }

    menu::IDM_VIEW_AUTO_UPDATE => {
        // 自動更新（ディレクトリ監視）の一時停止をトグルする（#1375）。停止/再開に伴う
        // 監視の張り直しと、再開時の取り込み直しはコントローラー側が担う。
        use crate::presentation::windows::window_state::DirWatcherController;
        DirWatcherController::toggle_auto_update(state, window);
    }

    menu::IDM_WINDOW_CENTER => {
        // ウィンドウを主モニターの作業領域中央へ（#1419）。起動時の自動復帰と同じ引き戻し先で、
        // 「見失ったウィンドウをいつもの場所へ戻す」動作を手で呼べるようにする。
        crate::presentation::windows::main_window::placement::center_window_on_primary(window);
    }

    menu::IDM_OMNIBAR_SEARCH => {
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::activate_search(state, window);
    }

    menu::IDM_TOOLS_FIND_EMPTY_FOLDERS => {
        // 現在フォルダー配下の空フォルダーを検索結果として開く（#941）。条件が固定のため
        // Omnibar へは入らず、そのまま `search://...?empty=folders` へナビゲートする。
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::search_empty_folders(state, window);
    }

    menu::IDM_VIEW_FLATTEN_SUBFOLDERS => {
        // サブフォルダー平坦化トグル（#1424）。現在フォルダー配下の全項目を 1 枚に合流させた
        // `search://...?flatten=1` へ移動する／既に平坦化表示なら元フォルダーへ戻す。
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::toggle_flatten(state, window);
    }

    menu::IDM_VIEW_GRID => {
        // アクティブコンテンツペインを詳細 ⇄ グリッド（大アイコン）でトグルし、サムネイル
        // 生成ゲートを連動させる（#535）。
        ViewSettingsController::toggle_content_view_mode(state);
    }

    menu::IDM_VIEW_ICON_SIZE_MEDIUM => {
        // グリッドのアイコンサイズを中にする（#883）。詳細表示中ならグリッドへ切り替える。
        use crate::presentation::itemviews::item_list_view::IconSize;
        ViewSettingsController::set_icon_size(state, IconSize::Medium);
    }

    menu::IDM_VIEW_ICON_SIZE_LARGE => {
        use crate::presentation::itemviews::item_list_view::IconSize;
        ViewSettingsController::set_icon_size(state, IconSize::Large);
    }

    menu::IDM_VIEW_ICON_SIZE_EXTRA_LARGE => {
        use crate::presentation::itemviews::item_list_view::IconSize;
        ViewSettingsController::set_icon_size(state, IconSize::ExtraLarge);
    }

    menu::IDM_VIEW_SORT_NAME => {
        // キーボード・パレットからの並べ替え（#1480）。基準のコマンドは昇降を、昇降のコマンドは
        // 基準を保つ。適用・永続化・背景ソートは列ヘッダーと同じ `request_sort` へ合流する。
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::Name);
    }

    menu::IDM_VIEW_SORT_SIZE => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::Size);
    }

    menu::IDM_VIEW_SORT_MODIFIED => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::ModifiedTime);
    }

    menu::IDM_VIEW_SORT_CREATED => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::CreatedTime);
    }

    menu::IDM_VIEW_SORT_TYPE => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_sort_role(state, SortRole::Type);
    }

    menu::IDM_VIEW_SORT_DATE_TAKEN => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::DateTaken));
    }

    menu::IDM_VIEW_SORT_DIMENSIONS => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::Dimensions));
    }

    menu::IDM_VIEW_SORT_TITLE => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::Title));
    }

    menu::IDM_VIEW_SORT_ARTIST => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::Artist));
    }

    menu::IDM_VIEW_SORT_ALBUM => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::Album));
    }

    menu::IDM_VIEW_SORT_PAGES => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_sort_role(state, SortRole::Metadata(MetadataField::PageCount));
    }

    menu::IDM_VIEW_SORT_ASCENDING => {
        ViewSettingsController::set_sort_descending(state, false);
    }

    menu::IDM_VIEW_SORT_DESCENDING => {
        ViewSettingsController::set_sort_descending(state, true);
    }

    // 副キー（#1462）。Ctrl+列ヘッダークリックと同じ `toggle_secondary_sort`。
    menu::IDM_VIEW_SORT_THEN_NAME => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Name,
        );
    }

    menu::IDM_VIEW_SORT_THEN_SIZE => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Size,
        );
    }

    menu::IDM_VIEW_SORT_THEN_MODIFIED => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::ModifiedTime,
        );
    }

    menu::IDM_VIEW_SORT_THEN_CREATED => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::CreatedTime,
        );
    }

    menu::IDM_VIEW_SORT_THEN_TYPE => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Type,
        );
    }

    menu::IDM_VIEW_SORT_THEN_DATE_TAKEN => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::DateTaken,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_DIMENSIONS => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Dimensions,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_TITLE => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Title,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_ARTIST => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_ALBUM => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Album,
            ),
        );
    }

    menu::IDM_VIEW_SORT_THEN_PAGES => {
        ViewSettingsController::toggle_secondary_sort(
            state,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::PageCount,
            ),
        );
    }

    menu::IDM_VIEW_SORT_CLEAR_SECONDARY => {
        ViewSettingsController::clear_secondary_sort(state);
    }

    menu::IDM_VIEW_SORT_NEXT_ROLE => {
        ViewSettingsController::cycle_sort_role(state, true);
    }

    menu::IDM_VIEW_SORT_PREV_ROLE => {
        ViewSettingsController::cycle_sort_role(state, false);
    }

    menu::IDM_VIEW_GROUP_NONE => {
        // グループ表示を解除する（#880）。
        ViewSettingsController::set_group_role(state, None);
    }

    menu::IDM_VIEW_GROUP_NAME => {
        // 名前（頭文字）でグループ化する（#880）。グループ内の並びは現在のソートのまま。
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::Name));
    }

    menu::IDM_VIEW_GROUP_TYPE => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::Type));
    }

    menu::IDM_VIEW_GROUP_MODIFIED => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::ModifiedTime));
    }

    menu::IDM_VIEW_GROUP_CREATED => {
        // 作成日時でグループ化する（#1500）。供給しない FS では全件が「不明」の 1 グループになる。
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::CreatedTime));
    }

    menu::IDM_VIEW_GROUP_SIZE => {
        use crate::application::item_model::SortRole;
        ViewSettingsController::set_group_role(state, Some(SortRole::Size));
    }

    menu::IDM_VIEW_GROUP_DATE_TAKEN => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::DateTaken)));
    }

    menu::IDM_VIEW_GROUP_DIMENSIONS => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::Dimensions)));
    }

    menu::IDM_VIEW_GROUP_TITLE => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::Title)));
    }

    menu::IDM_VIEW_GROUP_ARTIST => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::Artist)));
    }

    menu::IDM_VIEW_GROUP_ALBUM => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::Album)));
    }

    menu::IDM_VIEW_GROUP_PAGES => {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        ViewSettingsController::set_group_role(state, Some(SortRole::Metadata(MetadataField::PageCount)));
    }

    menu::IDM_VIEW_SHOW_HIDDEN => {
        // 隠しファイル表示をトグルし、フォルダー単位で永続化して現在フォルダーを再列挙する（#835）。
        ViewSettingsController::toggle_show_hidden(state);
    }

    menu::IDM_VIEW_SUSPEND_GLOBAL_HIDE => {
        // 常時非表示パターン（#1457）の一時解除をトグルし、全ペインと現在フォルダーのツリーノードを取り直す。
        ViewSettingsController::toggle_global_hide(state, window);
    }

    menu::IDM_VIEW_APPLY_VIEWPROPS => {
        // 現在フォルダーの表示設定を、その配下すべてのサブフォルダーへ再帰適用する（#485）。
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;
        FileOperationController::apply_view_props_to_subtree(state, window);
    }

    menu::IDM_VIEW_RESET_VIEWPROPS => {
        // 現在フォルダーの個別ビュー設定を捨てて既定へ戻す（#1492）。反映は再列挙で行う
        // （隠しファイル表示は項目集合が変わるため、ビューへの書き戻しでは戻せない）。
        ViewSettingsController::reset_folder_view(state);
    }

    menu::IDM_VIEW_PREVIEW => {
        // プレビューペインの表示をトグルする（#795）。ホスト生成・レイアウト・初回生成投入は
        // コントローラーに集約する。
        crate::presentation::windows::window_state::PreviewController::toggle(state, window);
    }

    menu::IDM_VIEW_INFO_PANE => {
        // 詳細ペインの表示をトグルする（#1507）。プレビューと同じ右ドックを詳細タブで開閉する。
        crate::presentation::windows::window_state::PreviewController::toggle_info_pane(
            state, window,
        );
    }

    menu::IDM_VIEW_PREVIEW_WINDOW => {
        // サイドペインを別窓 ⇄ 右ドックで切り替える（#1443）。
        crate::presentation::windows::window_state::PreviewController::toggle_window(
            state, window,
        );
    }

    menu::IDM_VIEW_PREVIEW_WINDOW_TOPMOST => {
        // 別窓を常に最前面にするかを切り替える（#1443）。
        crate::presentation::windows::window_state::PreviewController::toggle_window_topmost(
            state,
        );
    }

    menu::IDM_VIEW_SWITCH_SIDE_PANE_TAB => {
        // 開いているサイドペインのタブだけを入れ替える（#2611）。タブ帯のクリックと同じ本体。
        crate::presentation::windows::window_state::PreviewController::switch_tab(state, window);
    }

    menu::IDM_PREVIEW_ENCODING => {
        // プレビュー中のテキストを別の文字コードで読み直す（#1361）。押した時点の内容で候補の
        // ポップアップを組み、選ばれた文字コードで保持済みのバイト列を復号し直す。
        //
        // **開くのは投函してから**（#1725）。ここは `&mut WindowState` を握っている最中で、
        // ポップアップのモーダルループはその借用と重なる。
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::PreviewEncoding,
            ),
        );
    }

    menu::IDM_VIEW_GROUP_MENU => {
        // グループ表示の基準のポップアップ（#2570）。選んだ項目は `WM_COMMAND` で上の
        // `IDM_VIEW_GROUP_*` の腕へ合流する。開くのは投函してから（`IDM_VIEW_SORT_MENU` と同じ理由）。
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::Group));
    }

    menu::IDM_FILTER_PRESET => {
        // 即時フィルターのプリセット（#1356）。候補は組み込みの固定表なので値は運ばず、
        // 開く側が日付をその場で解決する。**開くのは投函してから**（#1725）——ここは
        // `&mut WindowState` を握っている最中で、ポップアップのモーダルループはその借用と重なる。
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::FilterPreset));
    }

    menu::IDM_VIEW_SORT_MENU => {
        // 並べ替えの基準と昇降のポップアップ（#1480）。選んだ項目は `WM_COMMAND` で上の
        // `IDM_VIEW_SORT_*` の腕へ合流する。**開くのは投函してから**（#1725、`IDM_FILTER_PRESET`
        // と同じ理由）——ここは `&mut WindowState` を握っている最中で、ポップアップの
        // モーダルループはその借用と重なる。
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::Sort));
    }

    menu::IDM_SEARCH_SAVED_FILTER => {
        // 保存したフィルターで検索する（#1451）。候補は設定次第なので、開く側で読んで値で
        // 運ぶ。**開くのは投函してから**（#1725、`IDM_FILTER_PRESET` と同じ理由）。
        use crate::presentation::windows::window_state::saved_filter_menu::SavedFilterPurpose;
        post_app_message(
            window,
            AppMessage::ShowPopupMenu(PopupMenuKind::SavedFilter(SavedFilterPurpose::Search)),
        );
    }

    menu::IDM_FILTER_HOLD => {
        // 即時フィルターの照合語の保持を切り替える（#1347）。ポップアップを開かないので
        // 投函は要らない（`IDM_PREVIEW_LOAD_FULL` と同じ理由）。
        crate::presentation::windows::window_state::OmnibarController::toggle_held_filter(
            state, window,
        );
    }

    menu::IDM_FILTER_HOLD_SCOPE => {
        // 保持フィルターを操作にも適用するかの設定を切り替える（#2229）。ポップアップを
        // 開かないので投函は要らない（`IDM_FILTER_HOLD` と同じ理由）。
        // `config_repository` 未設定（テスト）なら no-op（`persist_view_mode_for_pane` と
        // 同じ規約）。
        if let Some(repo) = &state.services.config_repository {
            let mut config = repo.load();
            let current = config.held_filter_scopes_operations();
            config
                .filter
                .get_or_insert_with(Default::default)
                .held_scopes_operations = Some(!current);
            let _ = repo.save(&config);
        }
        crate::presentation::windows::window_state::StatusUiController::update_status_info(state);
    }

    menu::IDM_PREVIEW_LOAD_FULL => {
        // プレビュー本文の続きを読み込む（#2002）。読み取りと復号はワーカーで走るので、
        // ここは要求を投げ直すだけ（ポップアップを開かないので投函は要らない）。
        crate::presentation::windows::window_state::PreviewController::load_full_text(state);
    }

    menu::IDM_PREVIEW_LOAD_EXCLUDED => {
        // 除外パターン（#1471）で止めたファイルを読み込む。投函が要らないのは
        // `IDM_PREVIEW_LOAD_FULL` と同じ理由。
        crate::presentation::windows::window_state::PreviewController::load_excluded(state);
    }

    // 画像プレビューの操作（#1488）。向きを変えるのは表示だけでファイルの中身は書き換えない
    // （選択が動けば元の向きへ戻る）。対象が無い場合はコントローラーがトーストで返すので、
    // ここは腕から `PreviewController::image_op` / `copy_image` を呼ぶだけにする
    // （ポップアップを開かないので投函は要らない。`IDM_PREVIEW_LOAD_FULL` と同じ理由）。
    menu::IDM_PREVIEW_ROTATE_LEFT => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::RotateLeft,
        );
    }

    menu::IDM_PREVIEW_ROTATE_RIGHT => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::RotateRight,
        );
    }

    menu::IDM_PREVIEW_FLIP_HORIZONTAL => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::FlipHorizontal,
        );
    }

    menu::IDM_PREVIEW_FLIP_VERTICAL => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::FlipVertical,
        );
    }

    menu::IDM_PREVIEW_ZOOM_ACTUAL => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::ActualSize,
        );
    }

    menu::IDM_PREVIEW_ZOOM_FIT => {
        crate::presentation::windows::window_state::PreviewController::image_op(
            state,
            crate::presentation::components::preview_host::ImageOp::Fit,
        );
    }

    menu::IDM_PREVIEW_COPY_IMAGE => {
        crate::presentation::windows::window_state::PreviewController::copy_image(state, window);
    }

    menu::IDM_PREVIEW_COPY_TEXT => {
        crate::presentation::windows::window_state::PreviewController::copy_text(state, window);
    }

    // プレビューの送り（#1408）。実体は一覧のカーソル移動で、プレビューはカーソルに追随して
    // 切り替わる。対象が無い（非表示・端）はコントローラーがトーストで返すので、ここは腕から
    // 呼ぶだけ（ポップアップを開かないので投函は要らない。`IDM_PREVIEW_LOAD_FULL` と同じ理由）。
    menu::IDM_PREVIEW_NEXT => {
        crate::presentation::windows::window_state::PreviewAdvanceController::advance(
            state,
            crate::presentation::windows::window_state::AdvanceDirection::Next,
        );
    }

    menu::IDM_PREVIEW_PREV => {
        crate::presentation::windows::window_state::PreviewAdvanceController::advance(
            state,
            crate::presentation::windows::window_state::AdvanceDirection::Prev,
        );
    }

    menu::IDM_PREVIEW_SLIDESHOW => {
        crate::presentation::windows::window_state::SlideshowController::toggle(state);
    }

    menu::IDM_ARCHIVE_ENCODING => {
        // 書庫のファイル名を別のコードページで読み直す（#1502）。押した時点の対象（選択中の
        // 書庫 / いま居る書庫）で候補のポップアップを組み、選ばれたコードページをその書庫だけに
        // 効かせる。指定は一覧と展開の双方へ同時に効く。投函する理由は上と同じ（#1725）。
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::ArchiveEncoding,
            ),
        );
    }

    menu::IDM_ARCHIVE_PASSWORD => {
        // 書庫のパスワードを明示的に預ける（#2177）。押した時点の対象（選択中の書庫 / いま
        // 居る書庫）をここで決めてから投函する——モーダルは `&mut WindowState` を握ったままでは
        // 開けない（#1725 / #1942）。
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::window_state::ArchivePasswordController;
        use crate::presentation::windows::window_state::archive_password_controller::PasswordBlocked;

        match ArchivePasswordController::resolve_target(state) {
            Ok(archive) => {
                post_app_message(
                    window,
                    AppMessage::ShowModalDialog(ModalDialogKind::ArchivePasswordEntry { archive }),
                );
            }
            Err(blocked) => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(match blocked {
                        PasswordBlocked::NoTarget => crate::fl!("toast-archive-password-no-target"),
                        PasswordBlocked::Unsupported => {
                            crate::fl!("toast-archive-password-unsupported")
                        }
                        PasswordBlocked::NotKeyable => {
                            crate::fl!("toast-archive-password-not-keyable")
                        }
                    }));
                }
            }
        }
    }

    // 詳細表示の可視カラム（#836）: 列ヘッダー右クリックメニューの各列項目。表示/非表示を
    // トグルしてフォルダー単位で `ViewProperties.visible_columns`（#478 経路）へ永続化する。
    // Name 列（`IDM_VIEW_COL_NAME`）は必須のため無効項目で掲載し、コマンドを発火しない
    // ＝ここに分岐が無いのは意図であり、`tests.rs` の allowlist へ理由付きで載せている（#1197）。
    menu::IDM_VIEW_COL_SIZE => {
        ViewSettingsController::toggle_column(state, crate::presentation::itemviews::columns::SIZE);
    }
    menu::IDM_VIEW_COL_TYPE => {
        ViewSettingsController::toggle_column(state, crate::presentation::itemviews::columns::TYPE);
    }
    menu::IDM_VIEW_COL_MODIFIED => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::MODIFIED,
        );
    }
    menu::IDM_VIEW_COL_CREATED => {
        // 作成日時（#1500）。値は列挙結果から同期で引けるので、解決の投入ゲートは要らない。
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::CREATED,
        );
    }
    menu::IDM_VIEW_COL_STATUS => {
        // クラウド同期状態（#1105）。ON にすると可視範囲へ解決が投入され始める。
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::STATUS,
        );
    }
    menu::IDM_VIEW_COL_ZONE => {
        // Zone.Identifier のゾーン（#1373）。ON にすると可視範囲へ解決が投入され始める。
        ViewSettingsController::toggle_column(state, crate::presentation::itemviews::columns::ZONE);
    }
    menu::IDM_VIEW_COL_TAGS => {
        // ファイルタグ（#1317）。値は装飾器が同期で埋めるので、解決の投入ゲートは要らない。
        ViewSettingsController::toggle_column(state, crate::presentation::itemviews::columns::TAGS);
    }
    menu::IDM_VIEW_COL_DATE_TAKEN => {
        // 項目メタデータ（#1385）。ON にすると可視範囲へ解決が投入され始める（6 列で共通）。
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::DATE_TAKEN,
        );
    }
    menu::IDM_VIEW_COL_DIMENSIONS => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::DIMENSIONS,
        );
    }
    menu::IDM_VIEW_COL_TITLE => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::TITLE,
        );
    }
    menu::IDM_VIEW_COL_ARTIST => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::ARTIST,
        );
    }
    menu::IDM_VIEW_COL_ALBUM => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::ALBUM,
        );
    }
    menu::IDM_VIEW_COL_PAGES => {
        ViewSettingsController::toggle_column(
            state,
            crate::presentation::itemviews::columns::PAGES,
        );
    }

    menu::IDM_VIEW_TREE => {
        state.ui.layout_state.show_tree_view = !state.ui.layout_state.show_tree_view;
        use crate::presentation::windows::main_window_layout::MainWindowLayout;
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
            MainWindowLayout::layout(window, state, rect.right - rect.left, rect.bottom - rect.top);
        }
        if state.ui.layout_state.show_tree_view {
            // ツリー表示 ON: 同一 URL でも強制的に現在パスへ同期する。
            PanelHost::reload(state, window);
        } else {
            // 消えるツリーの絞り込みを畳む（#1447）。
            crate::presentation::windows::window_state::OmnibarController::dismiss_tree_filter_for_hidden_tree(
                state, window,
            );
            // ツリー選択のロックも外す（#1898）。
            crate::presentation::windows::window_state::TreeController::release_lock_without_realign(
                state,
            );
            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::ListView;
            LayoutController::restore_active_pane_focus(state);
        }
    }

    menu::IDM_TREE_REVEAL_CURRENT => {
        // ツリーを現在地へ揃え直す（#1752）。`PanelHost::reload` ではなくコントローラーを
        // 直接呼ぶ——前者はプレビュー等の全パネルを叩き直すので、ツリーだけを揃えたい
        // この操作には広すぎる。**追随用の `sync_tree_with_current_path` ではない**
        // ——あちらはセクション見出しを開かないので、「すべて折りたたむ」の直後に呼んでも
        // 画面上は何も起きない（実機で確認済み）。
        use crate::presentation::windows::window_state::TreeController;
        TreeController::reveal_current_path(state, window);
    }

    menu::IDM_TREE_COLLAPSE_ALL => {
        // ツリーを全部畳む（#1752）。セクション見出しの折りたたみは保存時に
        // `collect_collapsed_sections` が拾うので、ここで config を触る必要は無い。
        use crate::presentation::windows::window_state::TreeController;
        TreeController::collapse_all_nodes(state, window);
    }

    menu::IDM_TREE_COLLAPSE_OTHERS => {
        // 現在地へ至る枝以外を畳む（#1468）。全部畳む → 現在地まで開き直す、の合成を
        // コントローラー側が持つ（ここで 2 つのコマンドを順に呼ぶと、後始末が 2 度走る）。
        use crate::presentation::windows::window_state::TreeController;
        TreeController::collapse_to_current_path(state, window);
    }

    menu::IDM_TREE_FILTER => {
        // ツリーの絞り込み入力へ入る（#1447）。ツリーにフォーカスがあるときの `/` と同じモード。
        // コマンドの出どころ（メニュー・パレット）によらずツリーを絞るので、フォーカスの振り分け
        // （`activate_for_focus`）は通さず直接入る。
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::activate_tree_filter(state, window);
    }

    menu::IDM_TREE_LOCK => {
        // ツリー選択のロックのトグル（#1898）。トーストとステータス更新はコントローラーが持つ。
        use crate::presentation::windows::window_state::TreeController;
        TreeController::toggle_lock(state, window);
    }

    // ツールバー / ステータスバーの表示切替（#1505）。状態を反転して
    // `apply_bar_visibility` へ渡すだけにする——帯の高さが変わったことに追随するもの
    // （Mica の延長量・トーストの下端余白・レイアウト）はすべてそこが持つ。
    menu::IDM_VIEW_TOOLBAR => {
        state.ui.layout_state.show_toolbar = !state.ui.layout_state.show_toolbar;
        if !state.ui.layout_state.show_toolbar {
            // 隠す前にフォーカスが帯に乗っていたら、見えない窓へ残さずコンテンツへ戻す。
            // `TabCycle` からも抜けるので、そのままだと Tab で脱出できなくなる。
            Self::rescue_focus_from_hidden_bar(state, HiddenBar::Toolbar);
        }
        LayoutController::apply_bar_visibility(state, window);
    }
    // フォルダーバー（#1431）。ツールバーと同じ形。
    menu::IDM_VIEW_FOLDER_BAR => {
        let show = !state.ui.layout_state.show_folder_bar;
        state.ui.layout_state.show_folder_bar = show;
        if !show {
            Self::rescue_focus_from_hidden_bar(state, HiddenBar::FolderBar);
        }
        // この 1 キーだけをその場で保存する。設定ダイアログの「登録フォルダー」パネルは
        // ディスク上の値でチェックを起こし、OK で無条件に書き戻す（`on_settings_changed` が全窓へ
        // 流す）。保存しないと、メニューで出した後に別のパネルだけ変えて OK したとき、開いた
        // 時点の古い値でバーが消える（#1431 のセルフレビュー）。
        if let Some(repo) = &state.services.config_repository {
            let mut config = repo.load();
            if config.window.show_folder_bar != show {
                config.window.show_folder_bar = show;
                if let Err(e) = repo.save(&config) {
                    log::warn!("フォルダーバーの表示状態を保存できませんでした: {e:?}");
                }
            }
        }
        LayoutController::apply_bar_visibility(state, window);
    }
    menu::IDM_VIEW_STATUS_BAR => {
        state.ui.layout_state.show_status_bar = !state.ui.layout_state.show_status_bar;
        LayoutController::apply_bar_visibility(state, window);
    }

    menu::IDM_NAV_UP => {
        // 親フォルダーへ移動。かつては KeyEvent{VK_BACK} を合成してキーボードの
        // handle_navigation へ戻していたが、コントローラーを直接呼ぶ（合成撤廃・#878）。
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_go_up(state, window, active_idx);
    }

    // ===== 表示モード / Omnibar（#878 キーボード束縛）=====
    menu::IDM_VIEW_SINGLE_PANE => {
        LayoutController::set_pane_mode(state, window, false);
    }
    menu::IDM_VIEW_DUAL_PANE => {
        LayoutController::set_pane_mode(state, window, true);
    }
    menu::IDM_OMNIBAR_EDIT => {
        // アドレスバーへフォーカス。既定はパンくずが可視なので、まず編集モードへ
        // 切り替えて COMBOBOX を出す（#676）。フォーカスと全選択は activate_edit が行う。
        crate::presentation::windows::window_state::OmnibarController::activate_edit(state, window);
    }
}

impl ViewHandler {
    /// モーダルダイアログの要求を投函する（#1940）。
    ///
    /// `dispatch_commands!` の腕は `&mut WindowState` を握っているので、ここで開いてはいけない。
    /// 投函すればコマンドの処理が終わってから開く＝そのときは借用が 1 つも生きていない。
    fn post_modal(window: HWND, kind: ModalDialogKind) {
        post_app_message(window, AppMessage::ShowModalDialog(kind));
    }

    /// 設定ダイアログを開く（[`ModalDialogKind::Settings`] の配送先）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——リポジトリ・フォルダー管理・migemo の `Arc` とフォントを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——何もしない（設定の反映は `SettingsDialog` 自身が保存経由で行う）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_settings(window: HWND) {
        // 区間 1。
        let Some((repo, folders, migemo, ui_font)) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| {
                let repo = state.services.config_repository.clone()?;
                Some((
                    repo,
                    state.services.registered_folder_manager.clone(),
                    state.ui.migemo.clone(),
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                ))
            })
        else {
            return;
        };
        // 区間 2。
        let _ = SettingsDialog::new(window, repo, folders, migemo).show(ui_font);
    }

    /// 設定一式を書き出す（[`ModalDialogKind::SettingsExport`] の配送先, #1957）。
    ///
    /// 借用は 1 区間も要らない——`run_export` は `HWND` しか見ない。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_settings_export(window: HWND) {
        crate::presentation::dialogs::settings_transfer::run_export(window);
    }

    /// 設定一式を読み込む（[`ModalDialogKind::SettingsImport`] の配送先, #1957）。
    ///
    /// 反映（[`AppMessage::SettingsImported`]）は読み込みが済んでから投函する
    /// （`settings_transfer::run_import` の doc 参照）。**ここでの投函はモーダルを閉じた後**
    /// なので、借用は 1 つも生きていない。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_settings_import(window: HWND) {
        if crate::presentation::dialogs::settings_transfer::run_import(window) {
            // 全窓へ（#798。`SettingsChanged` と同じ理由）。
            crate::presentation::windows::window_registry::broadcast(|| {
                AppMessage::SettingsImported
            });
        }
    }

    /// ショートカット一覧を開く（[`ModalDialogKind::ShortcutHelp`] の配送先）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_shortcut_help(window: HWND) {
        use crate::presentation::dialogs::shortcut_help_dialog::ShortcutHelpDialog;

        let Some(ui_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };
        if let Err(e) = ShortcutHelpDialog::new(window).show(ui_font) {
            log::error!("ショートカット一覧ダイアログの表示に失敗: {e}");
        }
    }

    /// バージョン情報を開く（[`ModalDialogKind::About`] の配送先）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_about(window: HWND) {
        use crate::presentation::dialogs::about_dialog::AboutDialog;

        let Some(ui_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };
        if let Err(e) = AboutDialog::new(window).show(ui_font) {
            log::error!("バージョン情報ダイアログの表示に失敗: {e}");
        }
    }

    /// ツールバー（またはフォルダーバー）を隠すときに、帯へ乗っていたフォーカスをコンテンツへ
    /// 戻す（#1505 / #1431）。
    ///
    /// コマンドバーは自前描画の 1 枚窓で `WS_TABSTOP` を持つ。`ShowWindow(SW_HIDE)` しても
    /// フォーカスは自動では移らず、見えない窓がキー入力を受け取り続ける（`TabCycle` からは
    /// 抜けているので `Tab` でも出られない）。パレットや `[keybindings]` から隠したときは
    /// フォーカスが帯に無いのが普通なので、**乗っているときだけ**戻す。
    ///
    /// **見る窓は隠す窓と同じ集合**（[`hidden_bar_windows`]）。DriveBar は帯の
    /// 兄弟で、クリックすると自分へ `SetFocus` する（`drive_bar/event_handler.rs`）ので、
    /// 帯本体だけを照合すると「DriveBar を触ってから隠した」ときに救出が漏れる（レビュー指摘）。
    /// 2 つの集合を別々に書かないことで、片方だけ増える事故を消してある。
    ///
    /// フォルダーバー（#1431）も同じ理由で同じ救出が要る。ただし**照合するのは隠すほうのバーの
    /// 窓だけ**（`hidden`）——表示されたまま残るほうのバーにフォーカスがあるときに奪わない。
    fn rescue_focus_from_hidden_bar(state: &WindowState, hidden: HiddenBar) {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;

        let focus = unsafe { GetFocus() };
        if focus.is_invalid() {
            // このスレッドにフォーカスが無い（別アプリが前面）。戻す先も無い。
            return;
        }
        if hidden_bar_windows(state, hidden).contains(&Some(focus)) {
            LayoutController::restore_active_pane_focus(state);
        }
    }
}

/// 表示を切り替えて隠すバー（[`ViewHandler::rescue_focus_from_hidden_bar`] の照合対象）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HiddenBar {
    /// コマンドバー（と、その兄弟の DriveBar）。
    Toolbar,
    /// フォルダーバー（#1431）。
    FolderBar,
}

/// 隠すバーの窓。ツールバーは [`MainWindowLayout::band_windows`]（隠す窓と同じ集合）。
///
/// [`MainWindowLayout::band_windows`]: crate::presentation::windows::main_window_layout::MainWindowLayout::band_windows
fn hidden_bar_windows(state: &WindowState, hidden: HiddenBar) -> Vec<Option<HWND>> {
    use crate::presentation::windows::main_window_layout::MainWindowLayout;
    match hidden {
        HiddenBar::Toolbar => state
            .ui
            .ui_components
            .toolbar
            .as_ref()
            .map(|tb| MainWindowLayout::band_windows(tb.as_ref()).to_vec())
            .unwrap_or_default(),
        HiddenBar::FolderBar => vec![
            state
                .ui
                .ui_components
                .folder_bar
                .as_ref()
                .map(|fb| fb.get_handle()),
        ],
    }
}
