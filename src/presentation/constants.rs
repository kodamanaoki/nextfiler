/// 製品名。i18n の対象にしない（訳す対象ではなく固有名）。
///
/// **綴りの単一ソース**（#1662）。カタログの表示文字列がここと一致することは
/// `the_catalog_spells_the_product_name_the_same_way_everywhere`（`infrastructure::i18n`）が、
/// リポジトリ全体の綴りは `tests/product_name_test.rs` が固定している。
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

    // ヘッダー帯（アドレスバー行 + ツールバー行）の寸法。#674/#822 の Mica 帯化で、
    // 帯の高さぶんフレームを延長する（`DwmExtendFrameIntoClientArea`）際にも使うため、
    // レイアウト（`layout_header`）と延長量が唯一の式（`header_band_height`）を共有する。
    /// アドレスバー行の内側トリム（枠を少し詰めて中身へ寄せる）。
    pub const ADDRESS_BAR_INNER_TRIM: i32 = 6;
    /// ツールバー行の内側トリム。
    pub const TOOLBAR_INNER_TRIM: i32 = 4;
    /// アドレスバー行とツールバー行の間の間隔。
    pub const HEADER_ROW_GAP: i32 = 2;
    /// 帯の下端余白。
    pub const HEADER_BOTTOM_GAP: i32 = 2;

    /// ヘッダー帯の総高さ（px, DPI 適用済み）。
    ///
    /// `layout_header` の Y 座標積み上げと同じ**項別スケール**で合算する。総和をまとめて
    /// スケールすると項ごとの丸めと 1px ずれ、帯と本体の境目に継ぎ目が出るため避ける。
    pub fn header_band_height(dpi: u32) -> i32 {
        let s = |v: i32| (v * dpi as i32) / 96;
        s(TOP_MARGIN)
            + s(ADDRESS_BAR_HEIGHT - ADDRESS_BAR_INNER_TRIM)
            + s(HEADER_ROW_GAP)
            + s(TOOLBAR_HEIGHT - TOOLBAR_INNER_TRIM)
            + s(HEADER_BOTTOM_GAP)
    }
    pub const TAB_CONTROL_HEIGHT: i32 = 32;
    pub const SPLITTER_HIT_TEST_TOLERANCE: i32 = 5;

    // splitter の分割比が取りうる範囲。**ドラッグ時のクランプと config からの復元が同じ値を
    // 見る**ようにここへ置く（#1420）。別々に持つと、片方だけ動かしたときに「手で config を
    // 書けばドラッグでは作れない比率にできる」状態がしれっとできる。
    /// ツリー幅（作業幅に対する比率）の下限。
    pub const TREE_SPLITTER_MIN: f32 = 0.1;
    /// ツリー幅の上限。ツリーが一覧を押し潰さないよう半分で止める。
    pub const TREE_SPLITTER_MAX: f32 = 0.5;
    /// 2 ペイン分割比（コンテンツ幅に対する比率）の下限。
    pub const PANE_SPLITTER_MIN: f32 = 0.1;
    /// 2 ペイン分割比の上限。
    pub const PANE_SPLITTER_MAX: f32 = 0.9;

    pub const MIN_WINDOW_WIDTH: i32 = 640;
    pub const MIN_WINDOW_HEIGHT: i32 = 480;

    // Tab Close Button
    pub const TAB_CLOSE_BUTTON_SIZE: i32 = 16;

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
    /// ドライブバーの幅。
    pub const COMMAND_BAR_DRIVE_WIDTH: i32 = 200;

    // DriveBar (#832) — Mica 帯上の不透明な島（自前描画）。96dpi 基準。
    /// 島（フィールド）の角丸半径。コマンドバーのバックプレート（#677）と揃える。
    pub const DRIVE_BAR_CORNER_RADIUS: i32 = 4;
    /// ドライブ名テキストの左端インセット。
    pub const DRIVE_BAR_TEXT_PADDING: i32 = 10;
    /// 右端のドロップダウン用シェブロン（Fluent E70D）のセル幅。
    pub const DRIVE_BAR_CHEVRON_SIZE: i32 = 16;
    /// 島の 1px 枠を描くための内側インセット（枠がクライアント端で欠けないよう確保する）。
    pub const DRIVE_BAR_FIELD_INSET: i32 = 1;

    // Tab Layout
    pub const TAB_MIN_WIDTH: i32 = 60;
    pub const TAB_LEFT_PADDING: i32 = 8;
    pub const TAB_RIGHT_PADDING: i32 = 4;
    pub const TAB_ICON_SIZE: i32 = 16;
    pub const TAB_ICON_GAP: i32 = 4;
    pub const TAB_CLOSE_GAP: i32 = 4;

    // 新規タブ(+)ボタン (#679) — タブ列の右端に置く正方ボタン。96dpi 基準。
    /// ボタンの一辺（正方形）。バー高 32 に収まる 4px グリッド値。
    pub const TAB_NEW_BUTTON_SIZE: i32 = 24;
    /// 末尾タブの右端〜ボタン左端の間隔。
    pub const TAB_NEW_BUTTON_GAP: i32 = 2;
    /// ボタン右端〜帯の右端の余白。タブ列が帯を超えたときのクランプ位置でもある。
    pub const TAB_NEW_BUTTON_MARGIN: i32 = 4;
    /// ボタン内のグリフキャンバス寸法。
    pub const TAB_NEW_BUTTON_GLYPH_SIZE: i32 = 16;

    // タブバーの横スクロール (#1257) — 最小幅でも収まらない枚数で出る左右のシェブロン。96dpi 基準。
    /// シェブロン 1 つの一辺（正方形）。+ ボタンと同じ大きさで帯の高さに収める。
    pub const TAB_SCROLL_BUTTON_SIZE: i32 = 24;
    /// シェブロンとタブ列の間隔。
    pub const TAB_SCROLL_BUTTON_GAP: i32 = 2;
    /// 左シェブロンの左端〜帯の左端の余白（+ ボタンの右端側と対称）。
    pub const TAB_SCROLL_BUTTON_MARGIN: i32 = 4;
    /// シェブロン内のグリフキャンバス寸法。+ の `Add` より小さい記号なので 1 段下げる。
    pub const TAB_SCROLL_GLYPH_SIZE: i32 = 12;
    /// ホイール 1 ノッチで送る幅。最小幅のタブ 1 枚ぶん。
    pub const TAB_SCROLL_WHEEL_STEP: i32 = 60;
    /// ドラッグ並べ替え中に帯の端で送る 1 コマの幅（#901 との合流）。
    pub const TAB_DRAG_SCROLL_STEP: i32 = 12;
    /// 端で送り続ける間隔（ミリ秒）。`STEP` と合わせて 96dpi で毎秒 400px。
    pub const TAB_DRAG_SCROLL_INTERVAL_MS: u32 = 30;

    // 読み込み中スピナー (#679) — タブのアイコン領域へ描く進行リング。96dpi 基準。
    /// リングの線幅。
    pub const TAB_SPINNER_THICKNESS: i32 = 2;
    /// アイコン矩形からリング外周までのインセット（線幅が矩形からはみ出さないよう確保する）。
    pub const TAB_SPINNER_INSET: i32 = 1;
    /// 回転の 1 コマの間隔（ミリ秒）。
    pub const TAB_SPINNER_INTERVAL_MS: u32 = 100;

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

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn header_band_height_at_96dpi_sums_components() {
            // 2 + (32-6) + 2 + (40-4) + 2 = 68
            assert_eq!(header_band_height(96), 68);
        }

        #[test]
        fn header_band_height_scales_with_dpi() {
            // 200% は各項が正確に 2 倍になるため総和も 2 倍。
            assert_eq!(header_band_height(192), 136);
            // 150% は項別スケールの積み上げ: 3 + 39 + 3 + 54 + 3 = 102。
            assert_eq!(header_band_height(144), 102);
        }
    }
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
    /// ホームビュー（#681）。ペインごとに 1 枚あり、一覧ビューと同じ矩形へ重ねて
    /// `home://` を表示している間だけ可視にする。
    pub const HOME_VIEW_1: i32 = 10;
    pub const HOME_VIEW_2: i32 = 11;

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

pub mod drag {
    /// ドラッグを滞留させてから「そこへ移る」までの待ち（ミリ秒）。
    ///
    /// 一覧・ツリーのスプリングローディング（#590 ツリー展開 / #902 リスト遷移）と、タブバーの
    /// 自動切替（#1498）が**同じ値を共有する**。どれも「ドラッグしたまま滞留したら移動先を
    /// 差し替える」という同じ操作なので、尺が場所ごとに違うと同じ手つきで結果が変わる。
    pub const SPRING_DELAY_MS: u32 = 700;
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
