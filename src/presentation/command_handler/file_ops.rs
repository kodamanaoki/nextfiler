use crate::domain::file_system::TransferPlacement::{Flat, Flatten, KeepFolders};
use crate::presentation::components::menu;
use crate::presentation::keyboard::binding;
use crate::presentation::windows::window_state::{
    MarkCopyController, MarkCopyDirection, MarkMemoryController, NavigationController,
    RolesController, StatusUiController, TagController, UserCommandController,
};
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    file_operation_controller::FileOperationController,
    file_ops_properties::FilePropertiesController, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct FileOpsHandler;

dispatch_commands! {
    /// ファイル操作・選択・マーク・Undo/Redo。
    ///
    /// メニュー / コマンドバー / パレット / キーボード束縛（#878）が同じ id で合流する。
    /// かつては IDM→KeyEvent を合成してキーボード match へ戻していたが、対応する
    /// コントローラーを直接呼ぶ（合成撤廃・#878）。
    FileOpsHandler(window, state, id_val);

    prelude {
        // 「新規作成」テンプレート（#884）。id は固定ではなくテンプレート一覧の並び順に振った
        // 動的帯なので、index へ戻して同じ一覧を引く（メニューはその一覧の先頭 n 件を載せる）。
        // 個々の id が `IDM_*` として存在しないため、下の表（`HANDLED_IDS`）ではなくここで捌く。
        if let Some(index) = menu::shellnew_cmd_index(id_val) {
            FileOperationController::handle_create_from_template(state, index);
            return Some(LRESULT(0));
        }
        // ユーザー定義外部コマンド（#867 / #1440）の帯（`USER_CMD_FIRST`）は**ここで捌かない**。
        //
        // この帯の id は設定の並び順 index を写しただけなので、実行するには
        // 「その id を並べたときの設定」が要る。`WM_COMMAND` は id しか運ばないため、ここで
        // 受けると設定を読み直すことになり、メニューを開いている隙に `config.toml` が
        // 並べ替わっていれば**利用者が見てクリックした名前とは別の外部プロセスが起動する**
        // （PR #1733 レビュー P2）。ポップアップは選ばれた id を同期に返すので、
        // `popup_host::with_state` の `data` でスナップショットを持ち越し、
        // `UserCommandController::entry_for_command_id` → `run_entry` と解決する。
        // したがってこの帯の id が `WM_COMMAND` に現れることは無い。
        // `[keybindings]` から名指しされたユーザー定義コマンド（#1344）。こちらが `WM_COMMAND`
        // で運べるのは、**並び順 index ではなくエイリアスの slot** だからである。どの登録かは
        // ここでその時点の設定から引き直してよい（エイリアスは並べ替えても同じ登録を指す）。
        if let Some(alias) = binding::user_command_alias(id_val) {
            UserCommandController::run_by_alias(state, &alias, window);
            return Some(LRESULT(0));
        }
        // ファイルタグの付与/解除（#1317）。これも固定 id ではなくタグ一覧の並び順に振った
        // 動的帯なので、index へ戻して同じ一覧を引く。
        if let Some(index) = menu::tag_cmd_index(id_val) {
            TagController::handle_toggle_tag(state, index);
            return Some(LRESULT(0));
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
    }

    menu::IDM_DIR_NEW => {
        FileOperationController::handle_create_dir(window);
    }

    // 新規フォルダー作成 + 選択項目の移動（#1412）。ダイアログの Shift+Enter と同じ結末で、
    // 違うのはチェックボックスが最初から入っていることだけ。
    menu::IDM_DIR_NEW_WITH_SELECTION => {
        FileOperationController::handle_create_dir_with_selection(window);
    }

    menu::IDM_EDIT_COPY => {
        FileOperationController::handle_transfer_paths(state, window, false, Flat);
    }
    menu::IDM_EDIT_MOVE | menu::IDM_EDIT_CUT => {
        FileOperationController::handle_transfer_paths(state, window, true, Flat);
    }

    // 階層再現コピー / 移動（#1645）。宛先の決め方は上のコピー / 移動と同じで、置き方だけが違う。
    menu::IDM_EDIT_COPY_KEEP_FOLDERS => {
        FileOperationController::handle_transfer_paths(state, window, false, KeepFolders);
    }
    menu::IDM_EDIT_MOVE_KEEP_FOLDERS => {
        FileOperationController::handle_transfer_paths(state, window, true, KeepFolders);
    }

    // 集中複写 / 集中移動（#1479）。階層再現と対の向きで、所在を名前へ畳んで宛先の直下へ運ぶ。
    menu::IDM_EDIT_COPY_FLATTEN => {
        FileOperationController::handle_transfer_paths(state, window, false, Flatten);
    }
    menu::IDM_EDIT_MOVE_FLATTEN => {
        FileOperationController::handle_transfer_paths(state, window, true, Flatten);
    }

    // 別名でコピー / 移動（#1473）。宛先入力ダイアログに「名前」の行を足して 1 件だけ運ぶ。
    menu::IDM_EDIT_COPY_AS => {
        FileOperationController::handle_transfer_as(state, window, false);
    }
    menu::IDM_EDIT_MOVE_AS => {
        FileOperationController::handle_transfer_as(state, window, true);
    }

    // 条件付きコピー / 移動（#1451）。保存したフィルターを選ぶポップアップを開き、選ばれた
    // 条件で `handle_transfer_filtered` へ進む。**開くのは投函してから**（#1725）。
    menu::IDM_EDIT_COPY_FILTERED | menu::IDM_EDIT_MOVE_FILTERED => {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, PopupMenuKind, post_app_message,
        };
        use crate::presentation::windows::window_state::saved_filter_menu::SavedFilterPurpose;
        let is_move = id_val == menu::IDM_EDIT_MOVE_FILTERED;
        post_app_message(
            window,
            AppMessage::ShowPopupMenu(PopupMenuKind::SavedFilter(SavedFilterPurpose::Transfer {
                is_move,
            })),
        );
    }

    // 除外してコピー / 移動（#1406）。除外パターンを尋ね、一致しないものだけを反対ペインへ
    // 運ぶ。選択が空でも、ダイアログを開くこと自体は
    // `FileOperationController::handle_transfer_excluding` の内側で判定する。
    menu::IDM_EDIT_COPY_EXCLUDING | menu::IDM_EDIT_MOVE_EXCLUDING => {
        FileOperationController::handle_transfer_excluding(
            state,
            window,
            id_val == menu::IDM_EDIT_MOVE_EXCLUDING,
        );
    }

    // 条件付き削除（#2240）。保存したフィルターを選ぶポップアップを開き、選ばれた条件で
    // `handle_delete_filtered` へ進む。**開くのは投函してから**（#1725、条件付きコピー / 移動
    // と同じ）。
    menu::IDM_EDIT_DELETE_FILTERED => {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, PopupMenuKind, post_app_message,
        };
        use crate::presentation::windows::window_state::saved_filter_menu::SavedFilterPurpose;
        post_app_message(
            window,
            AppMessage::ShowPopupMenu(PopupMenuKind::SavedFilter(SavedFilterPurpose::Delete)),
        );
    }

    // フォルダーの中身を引き上げ（#1439）。
    menu::IDM_EDIT_LIFT_CONTENTS => {
        FileOperationController::handle_lift_contents(state, window);
    }

    // クリップボード（OS）へのコピー / 切り取り（#872）。上のペイン間転送とは別動作で、
    // シェル製 IDataObject を OleSetClipboard に載せて Explorer 等へ渡す。
    menu::IDM_CLIPBOARD_COPY => {
        FileOperationController::handle_clipboard_transfer(state, window, false);
    }
    menu::IDM_CLIPBOARD_CUT => {
        FileOperationController::handle_clipboard_transfer(state, window, true);
    }
    // クリップボードからの貼り付け（#873）。外部ドロップと同じ転送経路へ流す。
    menu::IDM_CLIPBOARD_PASTE => {
        FileOperationController::handle_clipboard_paste(state, window);
    }
    // 選択サブフォルダーへの直接貼り付け（#1501）。上と同じ実装を通り、宛先だけが
    // 一覧で選んだフォルダーになる。
    menu::IDM_PASTE_INTO_FOLDER => {
        FileOperationController::handle_paste_into_folder(state, window);
    }
    // クリップボード履歴から貼り付け（#1433）。一覧ポップアップを投函し、選んだ世代を載せ直して
    // 貼り付ける。**開くのは投函してから**（#1725）。
    menu::IDM_CLIPBOARD_PASTE_HISTORY => {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, PopupMenuKind, post_app_message,
        };
        post_app_message(
            window,
            AppMessage::ShowPopupMenu(PopupMenuKind::ClipboardHistory),
        );
    }

    // ファイル一括作成（#2678）。ダイアログを投函し、配送先（`BulkCreateController::open`）が
    // ジョブへつなぐ（チェックサムファイルの作成と同型）。
    menu::IDM_FILE_BULK_CREATE => {
        use crate::presentation::windows::window_state::BulkCreateController;
        BulkCreateController::start(state, window, active_idx);
    }

    // ショートカット（`.lnk`）作成（#882）。Ctrl+Shift ドロップ（#590）と同じ生成ジョブへ
    // 合流し、宛先だけがアクティブペインのカレントに固定される。
    menu::IDM_FILE_CREATE_SHORTCUT => {
        FileOperationController::handle_create_shortcuts(state);
    }

    // リンク（シンボリックリンク / ハードリンク / ジャンクション）作成（#1342）。宛先と種類は
    // 投函した入力ダイアログで訊き、配送先（`open_create_links`）がジョブへつなぐ。
    menu::IDM_FILE_CREATE_LINK => {
        FileOperationController::handle_create_links(state, window);
    }

    // ターミナルをここで開く（#877）。対象はカレントフォルダーで、選択項目は見ない。
    menu::IDM_TOOLS_OPEN_TERMINAL => {
        FileExecuteController::open_terminal_here(state, window);
    }

    // 管理者としてターミナルをここで開く（#1360）。対象は通常版と同じカレントフォルダー。
    menu::IDM_TOOLS_OPEN_TERMINAL_ADMIN => {
        FileExecuteController::open_admin_terminal_here(state, window);
    }

    // エクスプローラーで開く（#1360）。対象はカレントフォルダーで、選択項目は見ない。
    menu::IDM_TOOLS_OPEN_IN_EXPLORER => {
        FileExecuteController::open_in_explorer_here(state, window);
    }

    // ドライブの安全な取り外し（#1495）。対象はカレントフォルダーのあるドライブで、選択項目は
    // 見ない。取り外しの入口はすべて `EjectController::start` に合流する。
    menu::IDM_EJECT_DRIVE => {
        crate::presentation::windows::window_state::EjectController::eject_current_drive(
            state, window,
        );
    }

    // フォルダーのドライブ文字へのマウント / 解除（#1414）。対象はカレントフォルダーで、選択項目は
    // 見ない。マウントは `AppMessage::MountFolderRequested`、解除は `UnmountDriveRequested` を
    // 経て `DriveMountController` の唯一の合流点へ入る。
    menu::IDM_MOUNT_AS_DRIVE => {
        crate::presentation::windows::window_state::DriveMountController::mount_current_folder(
            state, window,
        );
    }
    menu::IDM_UNMOUNT_DRIVE => {
        crate::presentation::windows::window_state::DriveMountController::unmount_current_drive(
            state, window,
        );
    }

    // ネットワークドライブ（OS のネットワーク接続）の割り当てと切断（#1378）。#1329 の接続管理
    // （アプリ内の保存接続）とは別物。割り当ては OS 標準のダイアログを投函して開き、切断は
    // `DisconnectNetworkDriveRequested` を経て `NetworkDriveController::disconnect` に合流する。
    menu::IDM_MAP_NETWORK_DRIVE => {
        crate::presentation::windows::window_state::NetworkDriveController::map_from_current(
            state, window,
        );
    }
    menu::IDM_DISCONNECT_NETWORK_DRIVE => {
        crate::presentation::windows::window_state::NetworkDriveController::disconnect_current_drive(
            state, window,
        );
    }

    // ユーザー定義外部コマンドのランチャー（#867）。押した時点の設定でポップアップを組み、
    // 選ばれた登録を上の動的帯と同じ経路で起動する。
    //
    // **開くのは投函してから**（#1725）。ここは `&mut WindowState` を握っている最中で、
    // ポップアップのモーダルループはその借用と重なる。
    menu::IDM_TOOLS_USER_COMMANDS => {
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::UserCommandLauncher,
            ),
        );
    }

    // ファイル検証（#643）。計算ジョブを投げ、完了通知で結果ダイアログへ繋ぐ（#940 と同型）。
    menu::IDM_TOOLS_FILE_VERIFY => {
        use crate::presentation::windows::window_state::FileVerifyController;
        FileVerifyController::start(state, active_idx);
    }

    // チェックサムファイルの作成・一括検証（#1391）。作成はオプションダイアログを投函し、
    // 検証はジョブを投げて完了通知で結果ダイアログへ繋ぐ（ファイル検証と同型）。
    menu::IDM_TOOLS_CREATE_CHECKSUM => {
        use crate::presentation::windows::window_state::ChecksumController;
        ChecksumController::start_create(state, window, active_idx);
    }
    menu::IDM_TOOLS_VERIFY_CHECKSUM => {
        use crate::presentation::windows::window_state::ChecksumController;
        ChecksumController::start_verify(state, active_idx);
    }

    // テキストの文字コード・改行コード一括変換（#1369）。判定ジョブを投げ、完了通知で
    // ダイアログ → 変換ジョブへ繋ぐ（条件付き削除 #2240 と同型）。
    menu::IDM_TOOLS_CONVERT_TEXT => {
        use crate::presentation::windows::window_state::TextConvertController;
        TextConvertController::start(state, active_idx);
    }

    // 画像ファイルそのものの回転（#2016）。対象と場所を確かめて回転ジョブを投げ、完了通知で
    // 件数と再エンコードの確認へ繋ぐ。
    menu::IDM_TOOLS_ROTATE_IMAGE_LEFT => {
        use crate::application::image_rotate::QuarterTurn;
        use crate::presentation::windows::window_state::ImageRotateController;
        ImageRotateController::start(state, active_idx, QuarterTurn::CounterClockwise);
    }
    menu::IDM_TOOLS_ROTATE_IMAGE_RIGHT => {
        use crate::application::image_rotate::QuarterTurn;
        use crate::presentation::windows::window_state::ImageRotateController;
        ImageRotateController::start(state, active_idx, QuarterTurn::Clockwise);
    }

    // 似た名前のフォルダーへの自動仕分け（#1368）。対象・候補・宛先を押した時点で確定させ、
    // プレビューダイアログ → 通常の転送の合流点へ繋ぐ。
    menu::IDM_TOOLS_SORT_SIMILAR => {
        FileOperationController::handle_similar_sort(state, window);
    }

    // 差分ツールで比較（#1382）。対象の選定と起動は `DiffController` が持つ。
    menu::IDM_TOOLS_EXTERNAL_DIFF => {
        use crate::presentation::windows::window_state::DiffController;
        DiffController::run(state, window);
    }

    // フォルダーサイズ計算（#39）。走査ジョブを投げ、途中経過と結果を専用通知で受け取る。
    menu::IDM_TOOLS_FOLDER_SIZE => {
        use crate::presentation::windows::window_state::FolderSizeController;
        FolderSizeController::start(state, active_idx);
    }

    // ディスク使用量の計算（#1481）。走査は同じで、占有（ハードリンクは 1 回）も求める。
    menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK => {
        use crate::presentation::windows::window_state::FolderSizeController;
        FolderSizeController::start_on_disk(state, active_idx);
    }

    // ファイルタイプサマリー（#1467）。列挙済みの項目を畳むだけなのでジョブは要らないが、
    // **開くのは投函してから**（#1957）。この腕は `&mut WindowState` を握っている最中で、
    // ダイアログのモーダルループはその借用と重なる。集計はここで済ませて値だけ載せる
    // ——押した時点の一覧・選択が対象という約束を、配送までの隙間に壊させないため。
    menu::IDM_TOOLS_FILE_TYPE_SUMMARY => {
        Self::open_file_type_summary(state, window, active_idx);
    }

    // ファイル一覧のエクスポート（#1366）。対象はここで確定させ、ダイアログは投函してから
    // 開く（#1957。オプションも保存先の選択もモーダルループを回す）。
    menu::IDM_TOOLS_EXPORT_LIST => {
        use crate::presentation::windows::window_state::ListExportController;
        ListExportController::start(state, window, active_idx);
    }

    // 重複ファイルの検索（#879）。走査ジョブを投げ、完了通知で結果ダイアログ → 削除へ繋ぐ。
    menu::IDM_TOOLS_FIND_DUPLICATES => {
        use crate::presentation::windows::window_state::DuplicateFinderController;
        DuplicateFinderController::start(window);
    }

    // パス / 名前のテキストコピー（#863）。上の 2 件が実体を載せるのに対し文字列だけを載せる。
    menu::IDM_COPY_PATH => {
        use crate::presentation::itemviews::clipboard::path_text::{PathFormatter, PathTextKind};
        FileOperationController::handle_copy_path_text(
            state,
            window,
            PathTextKind::Full,
            &PathFormatter::native(),
        );
    }
    menu::IDM_COPY_NAME => {
        use crate::presentation::itemviews::clipboard::path_text::{PathFormatter, PathTextKind};
        FileOperationController::handle_copy_path_text(
            state,
            window,
            PathTextKind::Name,
            &PathFormatter::native(),
        );
    }
    menu::IDM_COPY_PARENT_PATH => {
        use crate::presentation::itemviews::clipboard::path_text::{PathFormatter, PathTextKind};
        FileOperationController::handle_copy_path_text(
            state,
            window,
            PathTextKind::Parent,
            &PathFormatter::native(),
        );
    }

    // フルパスのコピーの書式違い（#1413）。対象は `IDM_COPY_PATH` と同じで綴りだけが違うので、
    // 8.3 の解決関数を含めて `handle_copy_path_format` の 1 か所で組み立てる。
    menu::IDM_COPY_PATH_QUOTED => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(state, window, PathFormat::Quoted);
    }
    menu::IDM_COPY_PATH_FORWARD_SLASH => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(state, window, PathFormat::ForwardSlash);
    }
    menu::IDM_COPY_PATH_DOUBLE_BACKSLASH => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(
            state,
            window,
            PathFormat::DoubleBackslash,
        );
    }
    menu::IDM_COPY_PATH_EXTENDED => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(state, window, PathFormat::Extended);
    }
    menu::IDM_COPY_PATH_SHORT => {
        use crate::presentation::itemviews::clipboard::path_text::PathFormat;
        FileOperationController::handle_copy_path_format(state, window, PathFormat::Short83);
    }

    // フォルダー構造のコピー（#1365）。列挙はジョブで、クリップボードへ載せるのは完了通知。
    menu::IDM_COPY_DIR_TREE => {
        FileOperationController::handle_copy_dir_tree(state);
    }

    menu::IDM_EDIT_DELETE => {
        FileOperationController::handle_delete_paths(state, window);
    }

    menu::IDM_EDIT_DELETE_PERMANENT => {
        FileOperationController::handle_delete_paths_permanently(state, window);
    }

    // ===== キーボード束縛（#878）で付与した list ファイル操作 =====
    menu::IDM_FILE_NEW => {
        FileOperationController::handle_create_file(state, active_idx, window);
    }
    menu::IDM_FILE_EDIT => {
        FileExecuteController::handle_edit_file(state, active_idx, window);
    }
    menu::IDM_FILE_INFO => {
        FilePropertiesController::handle_show_file_properties(state, active_idx, window);
    }
    menu::IDM_FILE_DUPLICATE => {
        // 一意名の解決を投入するだけなので `window` は要らない（入力ダイアログは解決の
        // 完了通知を受けてから開く。#1087）。
        FileOperationController::handle_duplicate_file(state, active_idx);
    }
    menu::IDM_FILE_EXECUTE => {
        FileExecuteController::handle_execute_file(state, active_idx, window);
    }
    menu::IDM_FILE_VIEW => {
        FileExecuteController::handle_view_file(state, active_idx, window);
    }
    menu::IDM_FILE_COMPRESS => {
        FileOperationController::handle_compress_paths(state, window);
    }
    menu::IDM_FILE_EXTRACT => {
        FileOperationController::handle_extract_paths(state, window);
    }
    menu::IDM_FILE_SPLIT => {
        FileOperationController::handle_split_file(state, window);
    }
    menu::IDM_FILE_JOIN => {
        FileOperationController::handle_join_files(state, window);
    }
    menu::IDM_FILE_TIMESTAMP => {
        FilePropertiesController::handle_update_timestamp(state, active_idx, window);
    }
    // ブロックの解除（#1373）。
    menu::IDM_FILE_UNBLOCK => {
        FilePropertiesController::handle_unblock(state, active_idx, window);
    }
    menu::IDM_PIN_FOLDER => {
        FileOperationController::handle_toggle_pinned_folder(state, window);
    }
    menu::IDM_TRANSFER_REGISTERED_COPY => {
        FileOperationController::handle_transfer_to_registered_folder(state, window, false);
    }
    menu::IDM_TRANSFER_REGISTERED_MOVE => {
        FileOperationController::handle_transfer_to_registered_folder(state, window, true);
    }
    menu::IDM_TRANSFER_CASCADE_COPY => {
        FileOperationController::handle_transfer_to_cascade_menu(state, window, false);
    }
    menu::IDM_TRANSFER_CASCADE_MOVE => {
        FileOperationController::handle_transfer_to_cascade_menu(state, window, true);
    }

    // ===== ツリーフォーカス版（#878）。ツリー選択パスが対象。パス未選択時は no-op。 =====
    menu::IDM_TREE_INFO => {
        // 対象ノードとその FS の解決はコントローラー側（#1123）。ツリーはペインと違う
        // FS のノードを指せるため、ノードの `VirtualPath` から FS を引く必要がある。
        FilePropertiesController::handle_show_tree_properties(state, window);
    }
    menu::IDM_TREE_ATTRIBUTES => {
        // タイムスタンプ側と同じく、対象ノードとその FS・パス形の解決はコントローラー側
        // （#1620 / #1545）。ロッシー形のパスを渡す経路はこの入口から無くした。
        FilePropertiesController::handle_show_tree_attributes(state, window);
    }
    menu::IDM_TREE_TIMESTAMP => {
        // 対象ノードとその FS・パス形の解決はコントローラー側（#1527 / #1545）。ツリーは
        // ペインと違う FS のノードを指せるうえ、FS へ渡してよいのは境界形のパスだけ。
        FilePropertiesController::handle_update_tree_timestamp(state, window);
    }

    // ===== 選択操作（#878）=====
    menu::IDM_SELECT_TOGGLE => {
        Self::toggle_selection_and_advance(state);
    }
    menu::IDM_SELECT_ALL_TOGGLE => {
        Self::toggle_select_all(state);
    }

    // パターン一括マーク（#860）。`G` で Omnibar のマークモードへ入り、確定した
    // パターンで該当行をマークする。`Shift+Home` は反転。直前パターンのトグルは #1525 で
    // 既定キー（`End`）を手放したのでメニュー / パレット / `[keybindings]` から起動する。
    menu::IDM_MARK_PATTERN => {
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::activate_mark(state, window);
    }
    // 名前付きプリセット（#1487）。候補は**ここで確定して**投函する——受信側で設定を引き直すと、
    // ポップアップを開いている隙に設定が変わったときに選んだのと違うパターンでマークが走る
    // （#1440 / #1358 と同じ壊れ方）。登録が 0 件なら開かずに知らせる（空のポップアップは
    // 「壊れている」と読まれる）。
    menu::IDM_MARK_PATTERN_PRESET => {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::OmnibarController;
        use crate::presentation::windows::window_state::mark_preset_menu::MarkPresetRequest;

        let presets = OmnibarController::resolve_mark_presets(state);
        if presets.is_empty() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-mark-preset-none")));
            }
        } else {
            post_app_message(window, AppMessage::ShowMarkPresetMenu(MarkPresetRequest { presets }));
        }
    }
    menu::IDM_MARK_PATTERN_TOGGLE => {
        use crate::presentation::windows::window_state::OmnibarController;
        OmnibarController::toggle_mark_with_last_pattern(state);
    }
    // フォルダー比較マーク（#861）。逆ペインと突き合わせ、条件ダイアログで選んだ差分をマークする。
    menu::IDM_COMPARE_MARK => {
        use crate::presentation::windows::window_state::FolderCompareController;
        FolderCompareController::mark_differences(window);
    }
    // フォルダーの同期（#940）。走査ジョブを投げ、完了通知でプレビュー → 実行へ繋ぐ。
    menu::IDM_FOLDER_SYNC => {
        use crate::presentation::windows::window_state::FolderSyncController;
        FolderSyncController::start(state);
    }
    menu::IDM_MARK_INVERT => {
        if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
            && let Some(lv) = &pane.active_tab().list_view
        {
            lv.invert_checks();
        }
        StatusUiController::update_status_bar(state);
    }
    menu::IDM_MARK_RESTORE => {
        MarkMemoryController::restore(state);
        StatusUiController::update_status_bar(state);
    }
    menu::IDM_MARK_TO_END => {
        if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
            && let Some(lv) = &pane.active_tab().list_view
        {
            lv.mark_to_end();
        }
        StatusUiController::update_status_bar(state);
    }
    menu::IDM_MARK_TO_START => {
        if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
            && let Some(lv) = &pane.active_tab().list_view
        {
            lv.mark_to_start();
        }
        StatusUiController::update_status_bar(state);
    }
    menu::IDM_MARK_RANGE_FROM_LAST => {
        let applied = state
            .ui
            .pane_manager
            .panes
            .get(active_idx)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|lv| lv.mark_range_from_anchor())
            .unwrap_or(false);
        if !applied {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-mark-range-no-anchor")));
            }
        }
        StatusUiController::update_status_bar(state);
    }
    // 同種マーク（#1459 M2）。名前の同一性はアクティブペインの FS が返す規則に従う（#970）。
    menu::IDM_MARK_SAME_EXTENSION | menu::IDM_MARK_SAME_BASENAME => {
        use crate::presentation::itemviews::controller::SimilarKind;
        let kind = if id_val == menu::IDM_MARK_SAME_EXTENSION {
            SimilarKind::Extension
        } else {
            SimilarKind::BaseName
        };
        let matched = state.ui.pane_manager.panes.get(active_idx).and_then(|pane| {
            let case = pane.get_current_fs().name_equivalence();
            pane.active_tab()
                .list_view
                .as_ref()
                .and_then(|lv| lv.mark_similar(kind, case))
        });
        if matched.is_none() {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-mark-similar-no-cursor")));
            }
        }
        StatusUiController::update_status_bar(state);
    }
    // 逆ペインへのマーク転写（#1459 M3）。名前の同一性は両ペインの FS の厳しい方に従う。
    menu::IDM_MARK_COPY_TO_OTHER => {
        MarkCopyController::copy_marks(state, MarkCopyDirection::ToOther);
    }
    menu::IDM_MARK_COPY_FROM_OTHER => {
        MarkCopyController::copy_marks(state, MarkCopyDirection::FromOther);
    }

    menu::IDM_EDIT_RENAME => {
        FileOperationController::handle_rename_path(state, window);
    }

    // `F2` のインラインリネーム（#899）。その場編集を開始できないときは
    // `handle_rename_path`（ダイアログ）へフォールバックする。
    menu::IDM_EDIT_RENAME_INLINE => {
        FileOperationController::handle_inline_rename(state, window);
    }

    // 一括リネーム（#935）。`IDM_EDIT_RENAME` が選択数で分岐するのに対し、こちらは選択が
    // 1 件でも常に一括ダイアログを開く（メニュー・コマンドパレットからの明示経路）。
    menu::IDM_BATCH_RENAME => {
        FileOperationController::handle_batch_rename(state, window);
    }

    // すべて選択（#677）。メニュー・コマンドバーの「…」・コマンドパレットから同じ ID で実行する
    // （レジストリでは `in_palette: true`）。
    menu::IDM_EDIT_SELECT_ALL => {
        if let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
            && let Some(lv) = &pane.active_tab().list_view
        {
            lv.select_all(true);
        }
        StatusUiController::update_status_bar(state);
    }

    menu::IDM_EDIT_UNDO => {
        crate::presentation::windows::window_state::UndoController::perform_undo(state, window);
    }

    menu::IDM_EDIT_REDO => {
        crate::presentation::windows::window_state::UndoController::perform_redo(state, window);
    }

    menu::IDM_EDIT_UNDO_HISTORY => {
        // 取り消し履歴（#1463）。開かず投函する——理由は `view.rs` の
        // `IDM_TOOLS_NOTIFICATIONS` の腕と同じ（モーダルループを借用の内側で回さない）。
        crate::presentation::command_handler::network::NetworkHandler::post_modal(
            window,
            crate::presentation::windows::main_window::app_message::ModalDialogKind::UndoHistory,
        );
    }

    menu::IDM_FILE_PROPERTIES => {
        FilePropertiesController::handle_show_properties(state, active_idx, window);
    }

    menu::IDM_TOGGLE_REGISTERED_FOLDER => {
        FileOperationController::handle_toggle_registered_folder(state, window);
    }

    menu::IDM_TOGGLE_REGISTERED_FOLDER_ITEM => {
        FileOperationController::handle_toggle_registered_folder_item(state, window);
    }

    menu::IDM_TOGGLE_PINNED_ITEM => {
        FileOperationController::handle_toggle_pinned_item(state, window);
    }

    menu::IDM_TAGS_MANAGE => {
        TagController::handle_manage_tags(state, window);
    }

    menu::IDM_TAGS_RULES => {
        TagController::handle_tag_rules(state, window);
    }

    menu::IDM_TAGS_SWEEP => {
        TagController::handle_sweep_missing(state, window);
    }

    // タグのクイック付与ポップアップ（#1410）。**開くのは投函してから**（#1725）——ここは
    // `&mut WindowState` を握っている最中で、ポップアップのモーダルループはその借用と重なる。
    menu::IDM_TAGS_QUICK => {
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::TagQuickAssign,
            ),
        );
    }

    // 選択項目のタグをすべて外す（#1410）。
    menu::IDM_TAGS_CLEAR => {
        TagController::handle_clear_tags(state);
    }

    // 選択項目を新しい一時タグにまとめる（#1769）。
    menu::IDM_TAGS_NEW_TEMPORARY => {
        TagController::handle_new_temporary_tag(state);
    }

    menu::IDM_UNPIN => {
        FileOperationController::handle_unpin_tree_node(state, window);
    }

    menu::IDM_EDIT_RESTORE => {
        FileOperationController::handle_restore_items(state, window);
    }

    menu::IDM_EDIT_RESTORE_ALL => {
        FileOperationController::handle_restore_all_items(state, window);
    }

    menu::IDM_EDIT_EMPTY_RECYCLE_BIN => {
        FileOperationController::handle_empty_recycle_bin(state, window);
    }

    menu::IDM_GO_VIRTUAL_TRASH => {
        FileOperationController::handle_go_virtual_trash(state, window);
    }
    menu::IDM_GO_RECYCLE_BIN => {
        FileOperationController::handle_go_recycle_bin(state, window);
    }

    // 一覧は投函して開く（#1942）。ここは `&mut WindowState` を握った腕なので、
    // モーダルループを回すと再入した `wnd_proc` が作る借用と重なる。
    menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG => {
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowModalDialog(
                crate::presentation::windows::main_window::app_message::ModalDialogKind::RegisteredFolders,
            ),
        );
    }
}

impl FileOpsHandler {
    /// 登録フォルダーの一覧を開く（[`ModalDialogKind::RegisteredFolders`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——一覧の管理オブジェクトとフォントを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、変更を保存し、選ばれた場所へ移動する。
    ///
    /// [`ModalDialogKind::RegisteredFolders`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::RegisteredFolders
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_registered_folders(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // 区間 1。
        let Some((manager, h_font, dialog_service)) = (unsafe { popup_host::state_of(window) })
            .map(|state| {
                (
                    state.services.registered_folder_manager.clone(),
                    state.ui.theme_state.h_font.unwrap_or_default(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        // 区間 2。
        let (nav_path, changed) =
            dialog_service.show_registered_folder_dialog(window, manager, h_font, None);
        // 区間 3。
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if changed {
            LayoutController::save_config(state, None);
        }

        // ナビゲーション用には［階層から選ぶ…］を出さない（`action_label` が `None`）ので、
        // `Cascade` は届かない（#1359）。
        if let Some(
            crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                path_str,
            ),
        ) = nav_path
        {
            let path = crate::domain::virtual_path::VirtualPath::from_string(&path_str);
            // アクティブペインはダイアログを閉じた**後**に読み直す（開く前の値だと、
            // モーダル中に切り替わっていたときに取り違える）。
            let active_idx = state.ui.pane_manager.active_pane_index();
            NavigationController::navigate_to_path(
                state,
                window,
                active_idx,
                path,
                Some(String::new()),
            );
        }

        LayoutController::restore_active_pane_focus(state);
    }
}

impl FileOpsHandler {
    /// ファイルタイプサマリー（#1467）の集計を作って投函する。
    ///
    /// **対象はここで確定させる。** 集計は列挙済みの項目を畳むだけ（I/O 無し・走査量は
    /// 表示件数ぶん）なので UI スレッドで同期に済み、配送を待つ理由が無い。逆に配送先で
    /// 数え直すと、投函から配送までの間に挟まった列挙の完了で**別の一覧**を数えうる。
    ///
    /// 数えるものが 1 件も無いときは開かずにトーストで返す——空の表を閉じるだけの操作に
    /// なるため（重複ファイル検索 #879 / ファイル検証 #643 と同じ判断）。
    pub(crate) fn open_file_type_summary(state: &mut WindowState, window: HWND, pane_index: usize) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        match Self::file_type_summary_modal(state, pane_index) {
            Some(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            None => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::info(crate::fl!(
                        "toast-file-type-summary-none"
                    )));
                }
            }
        }
    }

    /// 投函する材料を組む（#1467・純粋）。数えるものが 1 件も無ければ `None`。
    ///
    /// [`open_file_type_summary`](Self::open_file_type_summary) から切り出してあるのは、
    /// この配送先が**足場から回せない**ためである（自前のウィンドウで `run_modal_loop` を
    /// 回すので、`crate::tests::modal_pump` の `cannot_pump` に載っている）。回せない配送先を
    /// 通る入口は、材料を組む側をテストで固定する——そうしないと「一覧と選択を正しく数えて
    /// 載せたか」を確かめる手段が無くなる。
    pub(crate) fn file_type_summary_modal(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<crate::presentation::windows::main_window::app_message::ModalDialogKind> {
        use crate::presentation::windows::main_window::app_message::ModalDialogKind;

        let (all, selected) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|lv| lv.file_type_summaries())?;
        // 「選択だけが数えられる」ことは無い（選択は一覧の部分集合）ので、全件が空なら何も無い。
        if all.is_empty() {
            return None;
        }
        Some(ModalDialogKind::FileTypeSummary {
            all: Box::new(all),
            selected: selected.map(Box::new),
        })
    }

    /// `Space`（[`menu::IDM_SELECT_TOGGLE`]）: フォーカス項目の選択をトグルし、次項目へ
    /// フォーカスを進める。親ディレクトリ（`..`）はトグルしない。
    fn toggle_selection_and_advance(state: &mut WindowState) {
        use crate::domain::file_system::FileType;
        let active_idx = state.ui.pane_manager.active_pane_index();
        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
            && let Some(index) = lv.get_focused_item_index()
        {
            let is_parent_dir = lv
                .item_at(index as usize)
                .map(|item| item.file_type == FileType::ParentDir)
                .unwrap_or(false);

            if !is_parent_dir {
                lv.toggle_selection(index);

                let next_index = index + 1;
                if next_index < lv.get_item_count() {
                    lv.remove_selection_and_focus(index);
                    lv.set_selected_item(next_index);
                    lv.ensure_visible(next_index);
                }
            }
        }
        // 1 回の移動は 1 行だが、ビューはこのプログラム的スクロールを親へ通知しないので、
        // 投入済みの可視範囲は最初の位置に据え置かれたままになる。連打で下端を押し続けると
        // バッファ（`DEFAULT_VIEWPORT_BUFFER`）を越えた行が仮アイコンのまま残る（#1116）。
        RolesController::update_roles_viewport_for_active_tab(state, active_idx);
    }

    /// `Home`（[`menu::IDM_SELECT_ALL_TOGGLE`]）: 全選択と全解除をトグルする
    /// （何か選択済みなら全解除、なければ全選択）。
    fn toggle_select_all(state: &mut WindowState) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .list_view
        {
            let count = lv.get_item_count();
            if count > 0 {
                let any_checked = lv.has_any_checked();
                lv.select_all(!any_checked);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, icon_role_submitted, seed_list_with_viewport,
    };
    use std::path::PathBuf;

    /// `Space` の連打で下端を押し続けたとき、繰り下がって現れた行のロール解決が投入されること
    /// （#1116）。
    ///
    /// 1 回の移動は 1 行なのでバッファ（`DEFAULT_VIEWPORT_BUFFER` = 10 件）の内側だが、
    /// **投入済みの可視範囲そのものが動かない**ため、10 行を超えて送ると仮アイコンが残る。
    /// 「1 行ずつだから実害は小さい」は成り立たない。
    #[test]
    fn space_advance_submits_role_resolve_for_rows_scrolled_into_view() {
        let mut state = create_test_state();
        let items: Vec<FileItem> = (0..100)
            .map(|i| {
                let name = format!("f{i:03}.txt");
                FileItem::new(
                    name.clone(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        // 窓は先頭 10 行。seed 済みの範囲は 0..20（可視 10 + バッファ 10）。
        let viewport = seed_list_with_viewport(&mut state, items, 10);
        // 下端（表示 index 9）にカーソルを置く。
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_selected_item(9);
        }
        assert!(
            !icon_role_submitted(&state, 24),
            "前提: 表示 index 24 は seed 範囲（0..20）の外で未投入"
        );

        // 5 回送る → 窓は [5, 15) まで下がる。
        for _ in 0..5 {
            FileOpsHandler::toggle_selection_and_advance(&mut state);
        }

        assert_eq!(
            *viewport.lock().unwrap(),
            Some((5, 15)),
            "前提: 連続送りで窓が下がっている"
        );
        assert!(
            icon_role_submitted(&state, 24),
            "送りで可視範囲へ入った行にもロール解決が投入される（#1116）"
        );
    }
}
