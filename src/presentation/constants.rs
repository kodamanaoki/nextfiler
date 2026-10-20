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
    /// フォルダーバー行（#1431）の高さ（96 DPI 論理px）。`INNER_TRIM` は引かない＝行高そのもの。
    pub const FOLDER_BAR_HEIGHT: i32 = 28;

    /// ヘッダー帯の総高さ（px, DPI 適用済み）。`show_toolbar` が false のときはコマンドバー行
    /// （#1505）を積まない。
    ///
    /// `layout_header` の Y 座標積み上げと同じ**項別スケール**で合算する。総和をまとめて
    /// スケールすると項ごとの丸めと 1px ずれ、帯と本体の境目に継ぎ目が出るため避ける。
    ///
    /// **この式を読む所は 4 か所ある**（レイアウトの帯高さ・親 `WM_PAINT` の帯クリア・Mica の
    /// フレーム延長量・`apply_header_backdrop` の張り直し）。ツールバーを隠すと帯が縮むので、
    /// 1 か所でも古い高さのままだと帯の塗り・グラス・コンテンツ上端が食い違う。呼び出し側は
    /// 直にここを呼ばず `WindowState::header_band_height` を通すこと——引数を足したのは、
    /// 追加した当人が全部の呼び出し元を数え直さずに済ませられないようにするため（#1645 の
    /// 「同じ材料から 2 度導くと片方を忘れる」と同型）。
    pub fn header_band_height(dpi: u32, show_toolbar: bool, show_folder_bar: bool) -> i32 {
        let s = |v: i32| (v * dpi as i32) / 96;
        // ツールバーを隠すときは行の高さだけでなく**行間も**落とす。行間を残すと、
        // アドレスバーの下に用途の無い隙間が 1 行ぶん残る。
        let toolbar_row = if show_toolbar {
            s(HEADER_ROW_GAP) + s(TOOLBAR_HEIGHT - TOOLBAR_INNER_TRIM)
        } else {
            0
        };
        // フォルダーバー行（#1431）もツールバーと同じく、隠すときは行間ごと落とす。
        let folder_bar_row = if show_folder_bar {
            s(HEADER_ROW_GAP) + s(FOLDER_BAR_HEIGHT)
        } else {
            0
        };
        s(TOP_MARGIN)
            + s(ADDRESS_BAR_HEIGHT - ADDRESS_BAR_INNER_TRIM)
            + toolbar_row
            + folder_bar_row
            + s(HEADER_BOTTOM_GAP)
    }

    /// ステータスバー帯が占める高さ（96 DPI 論理px）。非表示（#1505）なら 0。
    ///
    /// **「隠したら 0」の判断はここ 1 か所**。読み手はレイアウト（コンテンツ下端・物理px）と
    /// トーストの下端余白（論理px）で単位が違うので、判断と単位変換を分けてある。別々に
    /// `if visible` を書くと、隠した後にトーストだけがバー 1 本ぶん浮いたままになる。
    pub fn status_bar_band_height_dip(visible: bool) -> i32 {
        if visible { STATUS_BAR_HEIGHT } else { 0 }
    }

    /// ステータスバー帯が占める高さ（px, DPI 適用済み）。
    pub fn status_bar_band_height(dpi: u32, visible: bool) -> i32 {
        (status_bar_band_height_dip(visible) * dpi as i32) / 96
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
    /// 入力欄の島（#2609）の角丸半径。DriveBar の島（`DRIVE_BAR_CORNER_RADIUS`）と同値。
    pub const BREADCRUMB_FIELD_RADIUS: i32 = 4;
    /// 島の枠 1px + 余白 1px。セグメントを縦方向へ内側へ寄せる論理 px。
    pub const BREADCRUMB_FIELD_INSET: i32 = 2;

    // Tree View
    pub const MAX_PATH_BUFFER_SIZE: usize = windows::Win32::Foundation::MAX_PATH as usize;

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn header_band_height_at_96dpi_sums_components() {
            // 2 + (32-6) + 2 + (40-4) + 2 = 68
            assert_eq!(header_band_height(96, true, false), 68);
        }

        #[test]
        fn header_band_height_scales_with_dpi() {
            // 200% は各項が正確に 2 倍になるため総和も 2 倍。
            assert_eq!(header_band_height(192, true, false), 136);
            // 150% は項別スケールの積み上げ: 3 + 39 + 3 + 54 + 3 = 102。
            assert_eq!(header_band_height(144, true, false), 102);
        }

        /// ツールバーを隠すと、帯からコマンドバー行**と行間**の 2 項がまとめて落ちる（#1505）。
        ///
        /// 差は DPI ごとに計算し直す（総和から割り戻すと項別スケールの丸めで 150% がずれる）。
        #[test]
        fn hiding_the_toolbar_drops_the_command_bar_row_and_its_gap() {
            let s = |v: i32, dpi: i32| (v * dpi) / 96;
            for dpi in [96u32, 120, 144, 192] {
                let d = dpi as i32;
                let row = s(HEADER_ROW_GAP, d) + s(TOOLBAR_HEIGHT - TOOLBAR_INNER_TRIM, d);
                assert_eq!(
                    header_band_height(dpi, false, false),
                    header_band_height(dpi, true, false) - row,
                    "{dpi} DPI: ツールバー行と行間のぶんだけ縮むこと"
                );
            }
            // 96 DPI の実値: 2 + (32-6) + 2 = 30。アドレスバー行と上下余白だけが残る。
            assert_eq!(header_band_height(96, false, false), 30);
        }

        /// フォルダーバー行（#1431）は行間と行高の 2 項がまとめて足される。
        #[test]
        fn header_band_height_adds_folder_bar_row() {
            // 96 DPI: 両方 98 / ツールバーだけ 68 / フォルダーバーだけ 60 / 両方なし 30。
            assert_eq!(header_band_height(96, true, true), 98);
            assert_eq!(header_band_height(96, true, false), 68);
            assert_eq!(header_band_height(96, false, true), 60);
            assert_eq!(header_band_height(96, false, false), 30);
            // 144 DPI（項別スケール）: 3+39+3+54+3+3+42 = 147 / 102 / 3+39+3+42+3 = 90 / 45。
            assert_eq!(header_band_height(144, true, true), 147);
            assert_eq!(header_band_height(144, true, false), 102);
            assert_eq!(header_band_height(144, false, true), 90);
            assert_eq!(header_band_height(144, false, false), 45);
        }

        /// ステータスバー帯は表示のときだけ場所を取る（#1505）。
        #[test]
        fn status_bar_band_height_is_zero_when_hidden() {
            assert_eq!(status_bar_band_height(96, true), 32);
            assert_eq!(status_bar_band_height(144, true), 48);
            for dpi in [96u32, 120, 144, 192] {
                assert_eq!(
                    status_bar_band_height(dpi, false),
                    0,
                    "{dpi} DPI: 非表示なら 0"
                );
            }
        }

        /// 論理px 版と物理px 版が同じ「隠したら 0」を返す（#1505）。
        ///
        /// 単位が違うだけの 2 つを別々に書くと、片方だけ `if visible` を落としても
        /// 気付けない（トーストの下端余白がバー 1 本ぶん浮く形で出る）。
        #[test]
        fn status_bar_band_height_units_agree() {
            assert_eq!(status_bar_band_height_dip(true), STATUS_BAR_HEIGHT);
            assert_eq!(status_bar_band_height_dip(false), 0);
            for visible in [true, false] {
                for dpi in [96u32, 120, 144, 192] {
                    assert_eq!(
                        status_bar_band_height(dpi, visible),
                        (status_bar_band_height_dip(visible) * dpi as i32) / 96,
                        "{dpi} DPI / visible={visible}"
                    );
                }
            }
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
    /// 登録フォルダー常設バー（#1431）。
    pub const FOLDER_BAR: i32 = 12;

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
    /// プレビューのスライドショー（#2015）の自動送り。主窓へ張り、
    /// `SlideshowController::on_tick` が受ける。
    pub const SLIDESHOW_TIMER_ID: usize = 9;
    /// pCloud（#2534）。pCloud のトークンにはリフレッシュトークンが無いので、更新は起きない。
    /// 保存期限（1 年）の 10 分前までは `try_background_refresh` が `Ok(false)` で抜け、それを
    /// 過ぎると `error-detail-no-refresh-token` の失敗になって再ログインを促す。他サービスと同じ
    /// 表に載せておくのは、ログイン成功の共通経路（`on_simple_cloud_login`）が種別ごとの
    /// タイマー ID を要るから。
    pub const PCLOUD_TOKEN_REFRESH_TIMER_ID: usize = 10;
}

pub mod shell {
    pub const GUID_THIS_PC: &str = "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
}
