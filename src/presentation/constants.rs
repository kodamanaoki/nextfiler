pub const APP_NAME: &str = "NextFiler";

pub mod layout {
    // 4px グリッド整列（#673）。TOP/SIDE_MARGIN=2 は面の外周ヘアラインのため据え置き。
    pub const TOP_MARGIN: i32 = 2;
    pub const SIDE_MARGIN: i32 = 2;
    pub const ADDRESS_BAR_HEIGHT: i32 = 32;
    pub const BRIDGE_MARGIN: i32 = 8;
    pub const TOOLBAR_HEIGHT: i32 = 40;
    pub const BOTTOM_MARGIN: i32 = 8;
    pub const STATUS_BAR_HEIGHT: i32 = 32;
    pub const TAB_CONTROL_HEIGHT: i32 = 32;
    pub const SPLITTER_HIT_TEST_TOLERANCE: i32 = 5;

    pub const MIN_WINDOW_WIDTH: i32 = 640;
    pub const MIN_WINDOW_HEIGHT: i32 = 480;

    // Tab Close Button
    pub const TAB_CLOSE_BUTTON_SIZE: i32 = 16;
    pub const TAB_CLOSE_BUTTON_MARGIN: i32 = 2;

    // Tab Corner
    pub const TAB_CORNER_RADIUS: i32 = 4;

    // Command Bar (#677) — 96dpi 基準。WinUI の CommandBar / AppBarButton に倣う。
    /// ボタンの一辺（正方形）。バー高（TOOLBAR_HEIGHT - 4 = 36）に収まる 4px グリッド値。
    pub const COMMAND_BAR_BUTTON_SIZE: i32 = 32;
    /// ボタン内のグリフキャンバス寸法。
    pub const COMMAND_BAR_ICON_SIZE: i32 = 16;
    /// ボタン間の間隔。
    pub const COMMAND_BAR_BUTTON_GAP: i32 = 4;
    /// hover / pressed バックプレートの角丸半径。
    pub const COMMAND_BAR_CORNER_RADIUS: i32 = 4;
    /// 区切り線の左右の余白。
    pub const COMMAND_BAR_SEPARATOR_MARGIN: i32 = 4;
    /// 区切り線の高さ（ボタンより短くして帯に馴染ませる）。
    pub const COMMAND_BAR_SEPARATOR_HEIGHT: i32 = 16;
    /// ドライブコンボの幅。
    pub const COMMAND_BAR_DRIVE_WIDTH: i32 = 200;
    /// ドライブコンボのドロップダウン展開高。
    pub const COMMAND_BAR_DRIVE_DROPDOWN_HEIGHT: i32 = 200;

    // Tab Layout
    pub const TAB_MIN_WIDTH: i32 = 60;
    pub const TAB_LEFT_PADDING: i32 = 8;
    pub const TAB_RIGHT_PADDING: i32 = 4;
    pub const TAB_ICON_SIZE: i32 = 16;
    pub const TAB_ICON_GAP: i32 = 4;
    pub const TAB_CLOSE_GAP: i32 = 4;

    // Breadcrumb (#676)
    /// 帯の左右端の余白。
    pub const BREADCRUMB_SIDE_PADDING: i32 = 4;
    /// セグメント 1 つの左右パディング（hover バックプレートの張り出し分）。
    pub const BREADCRUMB_SEGMENT_PADDING: i32 = 8;
    /// セグメント間シェブロン（Fluent E76C）のセル幅。
    pub const BREADCRUMB_CHEVRON_SIZE: i32 = 16;
    /// hover バックプレートの角丸半径。リスト/ツリーの選択（#675）と同じ 2px。
    pub const BREADCRUMB_CORNER_RADIUS: i32 = 2;

    // Tree View
    pub const MAX_PATH_BUFFER_SIZE: usize = windows::Win32::Foundation::MAX_PATH as usize;
}

pub mod id {
    // Main Window Controls
    pub const ADDRESS_BAR: i32 = 1;
    pub const DRIVE_BAR: i32 = 2;
    pub const STATUS_BAR: i32 = 3;
    pub const TREE_VIEW: i32 = 4;
    pub const LIST_VIEW: i32 = 5;
    pub const LIST_VIEW_2: i32 = 6;
    pub const TAB_CONTROL_1: i32 = 7;
    pub const TAB_CONTROL_2: i32 = 8;
    /// パンくずバー（#676）。アドレスバー（COMBOBOX）と同じ矩形に重ね、
    /// パンくずモードと編集モードで可視を入れ替える。
    pub const BREADCRUMB_BAR: i32 = 9;

    // Dialog Controls (Common)
    pub const ID_OK: i32 = 1;
    pub const ID_CANCEL: i32 = 2;

    // Property Dialog Specific
    pub const PROP_READONLY: isize = 101;
    pub const PROP_HIDDEN: isize = 102;
    pub const PROP_SYSTEM: isize = 103;
    pub const PROP_ARCHIVE: isize = 104;
}

// WM_APP カスタムメッセージのオフセット定数群は #685 で全廃した。全メッセージは
// `presentation::windows::main_window::app_message` の `AppMessage` enum + 単一 `WM_APP_DISPATCH`
// へ集約され、値の組み立ては同モジュールに一元化されている。

// 操作種別定数（`file_op`）は #694 で定義元の `application::job_manager::file_op` へ移設した。

pub mod time {
    use std::time::Duration;

    pub const SEARCH_INPUT_TIMEOUT: Duration = Duration::from_secs(1);
    pub const SEARCH_RESET_TIMEOUT: Duration = Duration::from_secs(3);

    // トークンリフレッシュ間隔: 5分 (SharePoint有効期限60分に対して)
    pub const TOKEN_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
}

pub mod timer {
    pub const SEARCH_TIMER_ID: usize = 1;
    pub const TOKEN_REFRESH_TIMER_ID: usize = 2;
    pub const ONEDRIVE_BUSINESS_TOKEN_REFRESH_TIMER_ID: usize = 3;
    pub const ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID: usize = 4;
    pub const GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID: usize = 5;
    pub const DROPBOX_TOKEN_REFRESH_TIMER_ID: usize = 6;
    /// 表示中ローカルフォルダーの存在確認 (#552)。親より上の階層の外部削除は監視で検知
    /// できないため、定期的に存在を確認し、消えていれば最寄りの祖先へフォールバックする。
    pub const FOLDER_EXISTENCE_TIMER_ID: usize = 7;
    pub const BOX_TOKEN_REFRESH_TIMER_ID: usize = 8;
}

pub mod shell {
    pub const GUID_THIS_PC: &str = "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
}
