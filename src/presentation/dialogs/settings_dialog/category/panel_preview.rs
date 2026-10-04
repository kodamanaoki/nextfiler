//! 「一般 > プレビュー」パネル（#1471）。プレビューペインの挙動をまとめる。
//!
//! - プレビューのファイル送りで隣のフォルダーへ続けるか（#1408）
//! - スライドショーの自動送り間隔（#2015）
//! - 自動では読み込まないファイルの除外パターン（#1471）
//!
//! 最初の 2 つは「表示」パネルにあったが、余白が無く除外の欄を足せないため一緒に移した。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_NUMBER, ES_WANTRETURN, SendMessageW,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, DEFAULT_SLIDESHOW_INTERVAL_SECS, MAX_SLIDESHOW_INTERVAL_SECS,
    MIN_SLIDESHOW_INTERVAL_SECS,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::read_edit;
use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（3200 番台がプレビュー）。
pub const ID_CHECK_PREVIEW_ADVANCE_ACROSS_FOLDERS: i32 = 3200;
pub const ID_LABEL_PREVIEW_SLIDESHOW_INTERVAL: i32 = 3201;
pub const ID_EDIT_PREVIEW_SLIDESHOW_INTERVAL: i32 = 3202;
pub const ID_LABEL_PREVIEW_EXCLUDES: i32 = 3203;
pub const ID_EDIT_PREVIEW_EXCLUDES: i32 = 3204;

// 行の矩形（96dpi 換算・`(x, y, width, height)`）。**`create` と `reposition` はこの表だけを
// 見る**（`panel_display.rs` が #1505 で踏んだ、座標の二重書きによる DPI 変更時の崩れを避ける）。
const ROW_ADVANCE_ACROSS_FOLDERS: (i32, i32, i32, i32) = (16, 16, 460, 24);
const ROW_SLIDESHOW_INTERVAL_LABEL: (i32, i32, i32, i32) = (16, 47, 460, 24);
const ROW_SLIDESHOW_INTERVAL_EDIT: (i32, i32, i32, i32) = (16, 78, 120, 24);
// 折り返す説明。高さは `LABEL_LINE_H` の整数倍で、**最も嵩む言語**で決める
// （`label_heights_fit_both_languages` が ja / en の両方を測る）。
const ROW_EXCLUDES_DESC: (i32, i32, i32, i32) = (16, 118, 460, LABEL_LINE_H * 5);
// 1 行 1 パターンの複数行入力。OK/キャンセルの領域（446）の手前で止める。
const ROW_EXCLUDES_EDIT: (i32, i32, i32, i32) = (16, 222, 460, 216);

/// 生成順に並べた行の矩形。`reposition` が [`PreviewPanel::controls_in_row_order`] と
/// **同じ長さの配列**として対にするので、片方だけ増やすとコンパイルが通らない。
const ROWS: [(i32, i32, i32, i32); 5] = [
    ROW_ADVANCE_ACROSS_FOLDERS,
    ROW_SLIDESHOW_INTERVAL_LABEL,
    ROW_SLIDESHOW_INTERVAL_EDIT,
    ROW_EXCLUDES_DESC,
    ROW_EXCLUDES_EDIT,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// フォント適用の対象。ラベルも含める。
const PREVIEW_IDS: [i32; ROWS.len()] = [
    ID_CHECK_PREVIEW_ADVANCE_ACROSS_FOLDERS,
    ID_LABEL_PREVIEW_SLIDESHOW_INTERVAL,
    ID_EDIT_PREVIEW_SLIDESHOW_INTERVAL,
    ID_LABEL_PREVIEW_EXCLUDES,
    ID_EDIT_PREVIEW_EXCLUDES,
];

/// プレビューカテゴリのパネル。ファイル送りでフォルダーを越えるか（#1408）・スライドショーの
/// 間隔（#2015）・自動読み込みの除外パターン（#1471）を保持する。
pub struct PreviewPanel {
    container: HWND,
    advance_across_folders: HWND,
    slideshow_interval_label: HWND,
    slideshow_interval: HWND,
    excludes_label: HWND,
    excludes: HWND,
}

/// 除外パターンを 1 行 1 件のテキストにする。`EDIT` の複数行は CRLF 区切り。
fn excludes_to_text(excludes: Option<&Vec<String>>) -> String {
    excludes.map(|v| v.join("\r\n")).unwrap_or_default()
}

/// 1 行 1 件のテキストを除外パターンの配列へ戻す。空行と前後の空白は落とす。
///
/// 空になっても `Some(vec![])` を書き出す（`panel_watch` と同じ）。`None` にすると
/// `skip_serializing_if = "Option::is_none"` でキーごと消え、「全部消した」のか
/// 「一度も書いていない」のかが区別できなくなる。
fn text_to_excludes(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// プレビューパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    // プレビューのファイル送りで隣のフォルダーへ続けて閲覧するか（#1408）。
    let advance_across_folders = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!(
            "settings-display-preview-advance-across-folders"
        ))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            ROW_ADVANCE_ACROSS_FOLDERS.0,
            ROW_ADVANCE_ACROSS_FOLDERS.1,
            ROW_ADVANCE_ACROSS_FOLDERS.2,
            ROW_ADVANCE_ACROSS_FOLDERS.3,
        )
        .id(ID_CHECK_PREVIEW_ADVANCE_ACROSS_FOLDERS)
        .build()?;

    // スライドショーの自動送り間隔（秒, #2015）。`panel_editor.rs` の閾値入力欄と同じ形
    // （ラベル + `EDIT`、`ES_NUMBER`）。空欄は既定へ倒す。
    let slideshow_interval_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-display-preview-slideshow-interval",
            default = DEFAULT_SLIDESHOW_INTERVAL_SECS.to_string()
        ))
        .rect(
            ROW_SLIDESHOW_INTERVAL_LABEL.0,
            ROW_SLIDESHOW_INTERVAL_LABEL.1,
            ROW_SLIDESHOW_INTERVAL_LABEL.2,
            ROW_SLIDESHOW_INTERVAL_LABEL.3,
        )
        .id(ID_LABEL_PREVIEW_SLIDESHOW_INTERVAL)
        .build()?;

    // 初期テキストは `panel_editor::threshold_text` と同じ規則（`None` は空欄）。
    let slideshow_interval_text = config
        .preview
        .as_ref()
        .and_then(|c| c.slideshow_interval_secs)
        .map(|v| v.to_string())
        .unwrap_or_default();
    let slideshow_interval = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&slideshow_interval_text)
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            ROW_SLIDESHOW_INTERVAL_EDIT.0,
            ROW_SLIDESHOW_INTERVAL_EDIT.1,
            ROW_SLIDESHOW_INTERVAL_EDIT.2,
            ROW_SLIDESHOW_INTERVAL_EDIT.3,
        )
        .id(ID_EDIT_PREVIEW_SLIDESHOW_INTERVAL)
        .build()?;

    // 自動では読み込まないファイルの除外パターン（#1471）。
    let excludes_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-preview-excludes-desc"))
        .rect(
            ROW_EXCLUDES_DESC.0,
            ROW_EXCLUDES_DESC.1,
            ROW_EXCLUDES_DESC.2,
            ROW_EXCLUDES_DESC.3,
        )
        .id(ID_LABEL_PREVIEW_EXCLUDES)
        .build()?;

    let excludes = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&excludes_to_text(
            config.preview.as_ref().and_then(|c| c.excludes.as_ref()),
        ))
        // ES_WANTRETURN が無いと Enter が既定ボタン（OK）へ行き、改行を入れられない。
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_VSCROLL
                | WINDOW_STYLE(ES_MULTILINE as u32)
                | WINDOW_STYLE(ES_WANTRETURN as u32)
                | WINDOW_STYLE(ES_AUTOVSCROLL as u32),
        )
        .rect(
            ROW_EXCLUDES_EDIT.0,
            ROW_EXCLUDES_EDIT.1,
            ROW_EXCLUDES_EDIT.2,
            ROW_EXCLUDES_EDIT.3,
        )
        .id(ID_EDIT_PREVIEW_EXCLUDES)
        .build()?;

    // #1408: 既定はオフ。`[preview]` セクションが無い旧 config も未チェックで開く。
    let advance_check = if config.preview_advance_across_folders() {
        BST_CHECKED
    } else {
        BST_UNCHECKED
    };
    unsafe {
        SendMessageW(
            advance_across_folders,
            BM_SETCHECK,
            Some(WPARAM(advance_check)),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &PREVIEW_IDS, h_font);

    Ok(Box::new(PreviewPanel {
        container: parent,
        advance_across_folders,
        slideshow_interval_label,
        slideshow_interval,
        excludes_label,
        excludes,
    }))
}

impl PreviewPanel {
    /// `ROWS` と 1:1 で対応する、生成順のコントロール。
    ///
    /// 長さを `ROWS` と同じに固定してあるので、行を足して片方だけ直すとコンパイルが
    /// 通らない（`zip` で組むと末尾が黙って落ちる）。
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.advance_across_folders,
            self.slideshow_interval_label,
            self.slideshow_interval,
            self.excludes_label,
            self.excludes,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for PreviewPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        write_preview_advance_across_folders(config, Self::is_checked(self.advance_across_folders));
        write_preview_slideshow_interval(
            config,
            clamp_slideshow_interval(read_number(self.slideshow_interval)),
        );
        write_preview_excludes(config, text_to_excludes(&read_edit(self.excludes)));
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // 座標は `create` と同じ表（`ROWS`）から引く。
            for (hwnd, r) in self.controls_in_row_order().into_iter().zip(ROWS) {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    s(r.0, dpi),
                    s(r.1, dpi),
                    s(r.2, dpi),
                    s(r.3, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &PREVIEW_IDS, font);
    }
}

/// プレビューのファイル送りで隣のフォルダーへ続けて閲覧するか（#1408）のチェック状態を
/// config へ書き出す。
///
/// 減光（#1429）・即時フィルター（#1442）・常時オートフィット（#1829）と同じく**既定側
/// （オフ）も明示的に書く**。書かないと、一度オンにしてから戻したときに
/// `advance_across_folders = true` が残り、設定で切ったのに送りがフォルダーを越え続ける。
///
/// `write_to_config` から切り出してあるのは、コントロールを作らずにこの規則を固定するため。
fn write_preview_advance_across_folders(config: &mut Config, checked: bool) {
    config
        .preview
        .get_or_insert_with(Default::default)
        .advance_across_folders = Some(checked);
}

/// スライドショーの自動送り間隔（秒, #2015）を config へ書き出す。
///
/// `None`（空欄）は**キーを消して**既定へ倒す（チェックボックス群と違い、既定側を明示的に
/// 書き出す必要が無い——読み手はクランプ付きの既定へ落ちるだけで、旧値が生き残る形が無い）。
/// `[preview]` セクションは `get_or_insert_with` で取り回すので、同じセクションの
/// `advance_across_folders` を巻き添えにしない。
fn write_preview_slideshow_interval(config: &mut Config, value: Option<i64>) {
    config
        .preview
        .get_or_insert_with(Default::default)
        .slideshow_interval_secs = value;
}

/// 除外パターン（#1471）を config へ書き出す。空でも `Some(vec![])`（[`text_to_excludes`] 参照）。
/// `[preview]` セクションは `get_or_insert_with` で取り回し、他のフィールドを巻き添えにしない。
fn write_preview_excludes(config: &mut Config, excludes: Vec<String>) {
    config.preview.get_or_insert_with(Default::default).excludes = Some(excludes);
}

/// 保存値と実際に効く値を揃えるため、書き出し側でもクランプする
/// （[`AppConfig::preview_slideshow_interval_secs`](Config::preview_slideshow_interval_secs) と
/// 同じ範囲）。手で書いた config を守るために読み出し側のクランプも残す。書き出し側を欠くと、
/// `99999` と打って保存した利用者には次に開いた欄にも `99999` が見え続け、実際は 3600 秒で
/// 動いていることが分からない（`panel_editor::clamp_threshold` と同じ理由・同じ形）。
///
/// `write_to_config` の外へ出してあるのは、`write_to_config` が HWND を要求してテストから
/// 呼べないため（中に置くとテスト側で丸め方を書き写すことになり、実装のクランプを外しても
/// 緑を出し続ける）。
fn clamp_slideshow_interval(typed: Option<i64>) -> Option<i64> {
    typed.map(|secs| secs.clamp(MIN_SLIDESHOW_INTERVAL_SECS, MAX_SLIDESHOW_INTERVAL_SECS))
}

/// 数値入力欄を読む。空欄は `None`（既定のまま）、数値として読めない入力も `None` に倒す。
///
/// `panel_editor.rs` の同名関数と同じ規則（`ES_NUMBER` が数字以外を弾くので、ここへ来る
/// 非数値は事実上「空欄」と桁あふれだけ）。`panel_editor` の関数は private なのでここへ複製する。
fn read_number(hwnd: HWND) -> Option<i64> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::PreviewConfig;

    /// 行が重ならず、生成順どおりに上から下へ積まれ、パネルの中に収まること。
    ///
    /// 生成順はそのまま Tab 順なので、**y が単調増加でないと Tab が画面を上下に飛ぶ**。
    /// 件数を `PREVIEW_IDS` と突き合わせるので、コントロールを足して `ROWS` へ載せ忘れても落ちる。
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        assert_eq!(
            ROWS.len(),
            PREVIEW_IDS.len(),
            "行の表とフォント適用の対象が食い違っている（コントロールを足して片方へ載せ忘れた）"
        );

        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert_eq!(x, 16, "行 {index}: 左端は揃える");
            assert!(width > 0 && height > 0, "行 {index}: 大きさが 0");
            assert!(
                y >= previous_bottom,
                "行 {index}: y={y} が直前の行の下端 {previous_bottom} と重なる"
            );
            previous_bottom = y + height;
        }
        assert!(
            previous_bottom <= BUTTON_AREA_TOP,
            "最下端 {previous_bottom} がパネルの高さ {BUTTON_AREA_TOP} を超えている"
        );
    }

    /// 折り返すラベルは、**ja と en の両方**で予約した行数に収まる。溢れた行は枠の下へ
    /// 静かに切れるので、文言を伸ばしたときにここで落とす。
    #[test]
    fn label_heights_fit_both_languages() {
        use crate::presentation::dialogs::layout_constants::{
            estimated_label_rows, ftl_message, reserved_label_rows,
        };

        let key = "settings-preview-excludes-desc";
        for locale in ["ja", "en"] {
            let text = ftl_message(locale, key);
            let needed = estimated_label_rows(&text, ROW_EXCLUDES_DESC.2);
            let reserved = reserved_label_rows(ROW_EXCLUDES_DESC.3);
            assert!(
                needed <= reserved,
                "{locale} の {key} が {needed} 行必要なのに {reserved} 行しか取っていない: {text}"
            );
        }
    }

    /// 除外パターンは、欄のテキストを経由しても変わらない。`\\*`・`L:\*` のような
    /// バックスラッシュを含む値が壊れないこと。空白行と前後の空白は落ちる。
    #[test]
    fn excludes_round_trip_through_the_edit_text() {
        let excludes = vec![r"\\*".to_string(), r"L:\*".to_string(), "*.iso".to_string()];
        let text = excludes_to_text(Some(&excludes));
        assert_eq!(text_to_excludes(&text), excludes);

        assert_eq!(
            text_to_excludes("  \\\\*  \r\n\r\n\t*.pdf\t\r\n   \r\n"),
            vec![r"\\*".to_string(), "*.pdf".to_string()],
            "空白行と前後の空白は落ちる"
        );
        assert_eq!(excludes_to_text(None), "");
        assert!(text_to_excludes("").is_empty());
    }

    /// 除外を書いても、同じ `[preview]` の他のフィールドを巻き添えにしない。
    /// 落ちる条件: 書き出しが `[preview]` を作り直して他を消す。空欄は `Some(vec![])`。
    #[test]
    fn writing_excludes_keeps_the_other_preview_fields() {
        let mut config = Config {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                slideshow_interval_secs: Some(9),
                excludes: None,
            }),
            ..Default::default()
        };

        write_preview_excludes(&mut config, vec![r"\\*".to_string()]);
        let preview = config.preview.as_ref().expect("[preview] は残る");
        assert_eq!(preview.excludes, Some(vec![r"\\*".to_string()]));
        assert_eq!(preview.advance_across_folders, Some(true));
        assert_eq!(preview.slideshow_interval_secs, Some(9));

        write_preview_excludes(&mut config, Vec::new());
        let preview = config.preview.as_ref().expect("[preview] は残る");
        assert_eq!(
            preview.excludes,
            Some(Vec::new()),
            "全部消した状態は None でなく空で残す"
        );
        assert_eq!(preview.advance_across_folders, Some(true));
        assert_eq!(preview.slideshow_interval_secs, Some(9));
    }

    /// #1408: オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が
    /// 生き残り、設定で切ったのに送りがフォルダーを越え続ける。
    #[test]
    fn turning_the_preview_crossing_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };

        write_preview_advance_across_folders(&mut config, false);

        assert_eq!(
            config
                .preview
                .as_ref()
                .expect("[preview] は残る")
                .advance_across_folders,
            Some(false)
        );
        assert!(!config.preview_advance_across_folders());
    }

    /// #1408: `[preview]` セクションが無い旧 config でも、オンにすればセクションごと作られる。
    #[test]
    fn turning_the_preview_crossing_on_creates_the_section() {
        let mut config = Config::default();

        write_preview_advance_across_folders(&mut config, true);

        assert!(config.preview_advance_across_folders());
    }

    /// #2015: 書き出し側のクランプ。空欄は既定のまま、範囲外は読み出し側と同じ 1〜3600 へ。
    /// **実装のクランプを外すと落ちる**（`Some(99_999)` がそのまま返る）。
    #[test]
    fn the_slideshow_interval_is_clamped_on_write() {
        assert_eq!(clamp_slideshow_interval(None), None, "空欄は既定のまま");
        assert_eq!(clamp_slideshow_interval(Some(5)), Some(5));
        assert_eq!(
            clamp_slideshow_interval(Some(0)),
            Some(MIN_SLIDESHOW_INTERVAL_SECS),
            "0 は下限へ"
        );
        assert_eq!(
            clamp_slideshow_interval(Some(-3)),
            Some(MIN_SLIDESHOW_INTERVAL_SECS),
            "負数は下限へ"
        );
        assert_eq!(
            clamp_slideshow_interval(Some(99_999)),
            Some(MAX_SLIDESHOW_INTERVAL_SECS),
            "上限超えは上限へ（保存値と効く値を揃える）"
        );
    }

    /// #2015: 空欄は `None`（既定へ倒す）、数値は書いたとおり書き出す。どちらも
    /// `advance_across_folders` を巻き添えにしない。
    #[test]
    fn a_blank_interval_writes_none_and_a_number_writes_the_number() {
        let mut config = Config {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                slideshow_interval_secs: Some(99),
                excludes: None,
            }),
            ..Default::default()
        };

        write_preview_slideshow_interval(&mut config, None);
        let preview = config.preview.as_ref().expect("[preview] は残る");
        assert_eq!(preview.slideshow_interval_secs, None);
        assert_eq!(
            preview.advance_across_folders,
            Some(true),
            "送りの設定を巻き添えにしない"
        );

        write_preview_slideshow_interval(&mut config, Some(7));
        let preview = config.preview.as_ref().expect("[preview] は残る");
        assert_eq!(preview.slideshow_interval_secs, Some(7));
        assert_eq!(
            preview.advance_across_folders,
            Some(true),
            "送りの設定を巻き添えにしない"
        );
    }
}
