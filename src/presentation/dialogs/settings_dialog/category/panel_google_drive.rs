//! Google Drive カテゴリのパネル。
//!
//! 認証情報（BYO credentials）と、**ネイティブ形式の書き出し形式**（#1885）を 1 ページに置く。
//! どちらも `[google_drive]` セクションへ書くので、パネルを分けると同じ表を 2 か所が
//! clone-modify-write することになる（[`SettingsPanel::write_to_config`] の規約）。
//!
//! 形式コンボの並び・保存文字列・表示名は、いずれも `domain::google_export` の宣言 1 か所から
//! 出る（[`ExportFormatChoice`]）。**並び順の index を書き写さない**——並びを 1 つ挟んだ瞬間に
//! 保存値がずれる（#1344 と同じ形）。4 つのコンボは種別が違うだけで作りが同じなので、
//! [`format_combo`] / [`selected_format`] の 1 本を型引数で回す。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_PASSWORD, GetWindowTextLengthW, GetWindowTextW, SendMessageW, WINDOW_STYLE,
    WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::google_export::{
    DocumentFormat, DrawingFormat, ExportFormatChoice, PresentationFormat, SpreadsheetFormat,
};
use crate::infrastructure::auth::dpapi_secret_store::{
    DpapiSecretStore, SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_GD_DESC_LABEL: i32 = 800;
pub const ID_GD_CLIENT_ID_LABEL: i32 = 801;
pub const ID_GD_CLIENT_ID_EDIT: i32 = 802;
pub const ID_GD_CLIENT_SECRET_LABEL: i32 = 803;
pub const ID_GD_CLIENT_SECRET_EDIT: i32 = 804;
// 書き出し形式（#1885）は **820 番から**。認証情報の続き（805〜）へ足すと 810〜814 の
// Box パネルへ食い込む——「パネルごとに帯を分ける」規約は 100 番区切りに見えて、実際には
// Google Drive が 800、Box が 810 と**10 番刻みで隣り合っている**。実機で `EnumChildWindows`
// を回して初めて気付いた（同じ id の STATIC と COMBOBOX が 1 つのダイアログに並んでいた）。
// 重複そのものは `settings_category_doc_test` の `panel_control_ids_are_unique` が縛る。
pub const ID_GD_EXPORT_DESC_LABEL: i32 = 820;
pub const ID_GD_EXPORT_DOCUMENT_LABEL: i32 = 821;
pub const ID_GD_EXPORT_DOCUMENT_COMBO: i32 = 822;
pub const ID_GD_EXPORT_SPREADSHEET_LABEL: i32 = 823;
pub const ID_GD_EXPORT_SPREADSHEET_COMBO: i32 = 824;
pub const ID_GD_EXPORT_PRESENTATION_LABEL: i32 = 825;
pub const ID_GD_EXPORT_PRESENTATION_COMBO: i32 = 826;
pub const ID_GD_EXPORT_DRAWING_LABEL: i32 = 827;
pub const ID_GD_EXPORT_DRAWING_COMBO: i32 = 828;

const ALL_IDS: [i32; 14] = [
    ID_GD_DESC_LABEL,
    ID_GD_CLIENT_ID_LABEL,
    ID_GD_CLIENT_ID_EDIT,
    ID_GD_CLIENT_SECRET_LABEL,
    ID_GD_CLIENT_SECRET_EDIT,
    ID_GD_EXPORT_DESC_LABEL,
    ID_GD_EXPORT_DOCUMENT_LABEL,
    ID_GD_EXPORT_DOCUMENT_COMBO,
    ID_GD_EXPORT_SPREADSHEET_LABEL,
    ID_GD_EXPORT_SPREADSHEET_COMBO,
    ID_GD_EXPORT_PRESENTATION_LABEL,
    ID_GD_EXPORT_PRESENTATION_COMBO,
    ID_GD_EXPORT_DRAWING_LABEL,
    ID_GD_EXPORT_DRAWING_COMBO,
];

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// 書き出し形式の説明ラベル（96 DPI 基準）。認証情報の入力欄の下から始める。
///
/// **3 行ぶんの高さを取る。** `STATIC` は折り返すが（#967）はみ出した行は描かれないので、
/// 足りないと説明の末尾——CSV / TSV が先頭のシートだけになる、という**選ぶ前に知りたい
/// ただし書き**——が黙って消える。余った高さは空白になるだけで害が無い（クラウド全般の
/// 説明が 2 行に 56px を取っているのと同じ考え方）。
const EXPORT_DESC: (i32, i32, i32, i32) = (16, 200, 460, 66);
/// 形式 1 行ぶんの y 座標（96 DPI 基準）。ドキュメント / スプレッドシート / スライド / 図形描画。
///
/// 最後の行の閉じたコンボの下端（368 + 24）は、OK / キャンセルの帯（446）の手前で収まる。
const EXPORT_ROW_Y: [i32; 4] = [272, 304, 336, 368];
/// ラベルの矩形（x, 幅, 高さ）。y は [`EXPORT_ROW_Y`]。
const EXPORT_LABEL: (i32, i32, i32) = (16, 190, 20);
/// コンボの矩形（x, 幅, 高さ）。**高さにはドロップダウンぶんを含める**（`CBS_DROPDOWNLIST`
/// の慣例。閉じた高さは自動）。y は [`EXPORT_ROW_Y`] から 2px 上げる（ラベルの字面と揃える）。
const EXPORT_COMBO: (i32, i32, i32) = (212, 264, 200);

/// Google Drive カテゴリのパネル。
///
/// `client_id` は config.toml、`client_secret` は DPAPI ストアに保存する
/// （toml には secret を残さない）。書き出し形式（#1885）は config.toml の
/// `[google_drive]` に拡張子と同じ綴りで書く。
pub struct GoogleDrivePanel {
    container: HWND,
    client_id: HWND,
    client_secret: HWND,
    export_document: HWND,
    export_spreadsheet: HWND,
    export_presentation: HWND,
    export_drawing: HWND,
}

/// 保存済みの綴りから、コンボの初期選択 index を決める。
///
/// **未知・未設定は既定の位置へ倒れる**（解決は `from_config_key` が単独で持つ）。
///
/// `create` の中へ直接書かず関数へ出してあるのは、あちらが HWND を要求してテストから
/// 呼べないため。中に置いたままだと倒し方をテスト側へ書き写すことになり、**実装の倒し方を
/// 外しても書き写しのほうが緑を出し続ける**（#1374 の `clamp_timeout` で実際に素通りした）。
fn format_index<F: ExportFormatChoice>(saved: Option<&str>) -> usize {
    let resolved = F::from_config_key(saved.unwrap_or_default());
    F::all().iter().position(|f| *f == resolved).unwrap_or(0)
}

/// ラベルとコンボを 1 行ぶん作り、保存済みの値を選んだコンボを返す。
fn format_combo<F: ExportFormatChoice>(
    parent: HWND,
    dpi: u32,
    label: &str,
    id_label: i32,
    id_combo: i32,
    y: i32,
    saved: Option<&String>,
) -> anyhow::Result<HWND> {
    ControlBuilder::new(parent, dpi)
        .text(label)
        .rect(EXPORT_LABEL.0, y, EXPORT_LABEL.1, EXPORT_LABEL.2)
        .id(id_label)
        .build()?;

    let combo = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(EXPORT_COMBO.0, y - 2, EXPORT_COMBO.1, EXPORT_COMBO.2)
        .id(id_combo)
        .build()?;

    // 表示名は `F::all()` の並び順で入れる（`write_to_config` が index で引き直す）。
    for format in F::all() {
        let wide: Vec<u16> = format
            .label()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    unsafe {
        SendMessageW(
            combo,
            CB_SETCURSEL,
            Some(WPARAM(format_index::<F>(saved.map(String::as_str)))),
            Some(LPARAM(0)),
        );
    }
    Ok(combo)
}

/// コンボの選択を形式へ戻す。**選択なし・範囲外は既定**。
fn selected_format<F: ExportFormatChoice>(combo: HWND) -> F {
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
    usize::try_from(index)
        .ok()
        .and_then(|i| F::all().get(i))
        .copied()
        .unwrap_or_default()
}

/// Google Drive 認証情報パネルのコントロールを生成する。
///
/// `client_id` は config.toml、`client_secret` は DPAPI ストアから読み込んで初期値とする。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let client_id_init = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_id.clone())
        .unwrap_or_default();
    let secret_init = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET)
        .load()
        .ok()
        .flatten()
        .unwrap_or_default();

    // 説明（Bring-your-own credentials の案内）
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-google-drive-description"))
        .rect(16, 12, 460, 56)
        .id(ID_GD_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-google-drive-client-id-label"))
        .rect(16, 80, 200, 20)
        .id(ID_GD_CLIENT_ID_LABEL)
        .build()?;

    let client_id = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&client_id_init)
        // ES_AUTOHSCROLL: 長い client_id を横スクロールで入力・表示できるようにする
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(16, 104, 460, 24)
        .id(ID_GD_CLIENT_ID_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-google-drive-client-secret-label"))
        .rect(16, 140, 200, 20)
        .id(ID_GD_CLIENT_SECRET_LABEL)
        .build()?;

    let client_secret = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&secret_init)
        .style(
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32),
        )
        .rect(16, 164, 460, 24)
        .id(ID_GD_CLIENT_SECRET_EDIT)
        .build()?;

    // ── 書き出し形式（#1885）───────────────────────────────────────────────
    let gd = config.google_drive.as_ref();
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-google-drive-export-description"))
        .rect(EXPORT_DESC.0, EXPORT_DESC.1, EXPORT_DESC.2, EXPORT_DESC.3)
        .id(ID_GD_EXPORT_DESC_LABEL)
        .build()?;

    let export_document = format_combo::<DocumentFormat>(
        parent,
        dpi,
        &crate::fl!("settings-google-drive-export-document-label"),
        ID_GD_EXPORT_DOCUMENT_LABEL,
        ID_GD_EXPORT_DOCUMENT_COMBO,
        EXPORT_ROW_Y[0],
        gd.and_then(|c| c.export_document.as_ref()),
    )?;
    let export_spreadsheet = format_combo::<SpreadsheetFormat>(
        parent,
        dpi,
        &crate::fl!("settings-google-drive-export-spreadsheet-label"),
        ID_GD_EXPORT_SPREADSHEET_LABEL,
        ID_GD_EXPORT_SPREADSHEET_COMBO,
        EXPORT_ROW_Y[1],
        gd.and_then(|c| c.export_spreadsheet.as_ref()),
    )?;
    let export_presentation = format_combo::<PresentationFormat>(
        parent,
        dpi,
        &crate::fl!("settings-google-drive-export-presentation-label"),
        ID_GD_EXPORT_PRESENTATION_LABEL,
        ID_GD_EXPORT_PRESENTATION_COMBO,
        EXPORT_ROW_Y[2],
        gd.and_then(|c| c.export_presentation.as_ref()),
    )?;
    let export_drawing = format_combo::<DrawingFormat>(
        parent,
        dpi,
        &crate::fl!("settings-google-drive-export-drawing-label"),
        ID_GD_EXPORT_DRAWING_LABEL,
        ID_GD_EXPORT_DRAWING_COMBO,
        EXPORT_ROW_Y[3],
        gd.and_then(|c| c.export_drawing.as_ref()),
    )?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(GoogleDrivePanel {
        container: parent,
        client_id,
        client_secret,
        export_document,
        export_spreadsheet,
        export_presentation,
        export_drawing,
    }))
}

impl SettingsPanel for GoogleDrivePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let client_id = read_edit(self.client_id);
        let client_secret = read_edit(self.client_secret);

        let mut gd = config.google_drive.clone().unwrap_or_default();
        gd.client_id = client_id;
        gd.client_secret = None; // toml には secret を残さない
        // 書き出し形式（#1885）。**既定でも書き出す**——省くと「既定に戻した」のか
        // 「一度も触っていない」のかが config から読めなくなる（アイコンの除外と同じ規約）。
        gd.export_document = Some(
            selected_format::<DocumentFormat>(self.export_document)
                .config_key()
                .to_string(),
        );
        gd.export_spreadsheet = Some(
            selected_format::<SpreadsheetFormat>(self.export_spreadsheet)
                .config_key()
                .to_string(),
        );
        gd.export_presentation = Some(
            selected_format::<PresentationFormat>(self.export_presentation)
                .config_key()
                .to_string(),
        );
        gd.export_drawing = Some(
            selected_format::<DrawingFormat>(self.export_drawing)
                .config_key()
                .to_string(),
        );
        config.google_drive = Some(gd);

        // client_secret は DPAPI ストアへ保存する（toml には書かない）。
        let store = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET);
        let result = match &client_secret {
            Some(secret) => store.save(secret),
            None => store.clear(),
        };
        if let Err(e) = result {
            log::error!("Failed to persist Google Drive client_secret: {e}");
        }
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, x: i32, y: i32, w: i32, h: i32| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(x, dpi),
                s(y, dpi),
                s(w, dpi),
                s(h, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_GD_DESC_LABEL) {
                place(ctrl, 16, 12, 460, 56);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_GD_CLIENT_ID_LABEL) {
                place(ctrl, 16, 80, 200, 20);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_GD_CLIENT_SECRET_LABEL) {
                place(ctrl, 16, 140, 200, 20);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_GD_EXPORT_DESC_LABEL) {
                place(
                    ctrl,
                    EXPORT_DESC.0,
                    EXPORT_DESC.1,
                    EXPORT_DESC.2,
                    EXPORT_DESC.3,
                );
            }
            // 形式のラベルは行の並びから引く（`create` と同じ 1 つの表を見る）。
            for (id, y) in [
                ID_GD_EXPORT_DOCUMENT_LABEL,
                ID_GD_EXPORT_SPREADSHEET_LABEL,
                ID_GD_EXPORT_PRESENTATION_LABEL,
                ID_GD_EXPORT_DRAWING_LABEL,
            ]
            .into_iter()
            .zip(EXPORT_ROW_Y)
            {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, EXPORT_LABEL.0, y, EXPORT_LABEL.1, EXPORT_LABEL.2);
                }
            }
        }
        place(self.client_id, 16, 104, 460, 24);
        place(self.client_secret, 16, 164, 460, 24);
        for (combo, y) in [
            self.export_document,
            self.export_spreadsheet,
            self.export_presentation,
            self.export_drawing,
        ]
        .into_iter()
        .zip(EXPORT_ROW_Y)
        {
            place(combo, EXPORT_COMBO.0, y - 2, EXPORT_COMBO.1, EXPORT_COMBO.2);
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

/// エディットからトリム済みテキストを読み取る。空欄は `None`。
fn read_edit(hwnd: HWND) -> Option<String> {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        let text = String::from_utf16_lossy(&buf[..len as usize]);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **保存済みの綴りが、その形式の位置を選ぶ。** index を書き写す実装だと、選択肢を 1 つ
    /// 挟んだ瞬間に「保存した形式と違うものが初期選択される」——しかも保存はその選択から
    /// 行われるので、設定ダイアログを開いて OK を押しただけで形式が変わる。
    #[test]
    fn a_saved_key_selects_that_format() {
        assert_eq!(format_index::<DocumentFormat>(Some("pdf")), 3);
        assert_eq!(format_index::<DocumentFormat>(Some("md")), 6);
        assert_eq!(format_index::<SpreadsheetFormat>(Some("csv")), 3);
        assert_eq!(format_index::<PresentationFormat>(Some("odp")), 1);
        assert_eq!(format_index::<DrawingFormat>(Some("svg")), 3);
    }

    /// **未設定・未知の綴りは既定の位置（先頭）**。ここが 0 以外へ倒れると、設定を書いて
    /// いない利用者がダイアログを開いて OK を押しただけで形式が変わる。
    #[test]
    fn an_unset_or_unknown_key_selects_the_default_position() {
        assert_eq!(format_index::<DocumentFormat>(None), 0);
        assert_eq!(format_index::<DocumentFormat>(Some("")), 0);
        assert_eq!(format_index::<DocumentFormat>(Some("word")), 0);
        assert_eq!(
            format_index::<SpreadsheetFormat>(Some("epub")),
            0,
            "他の種別でしか選べない綴りも既定へ倒す"
        );
    }

    /// **index から綴りへの往復が、全形式で成立する。** `format_index` と
    /// `ExportFormatChoice::all()` が同じ並びを見ていることの確認で、片方だけ並べ替えた
    /// 変異をここで捕まえる。
    #[test]
    fn every_format_round_trips_through_its_combo_position() {
        fn check<F: ExportFormatChoice + std::fmt::Debug>() {
            for (i, format) in F::all().iter().copied().enumerate() {
                assert_eq!(
                    format_index::<F>(Some(format.config_key())),
                    i,
                    "{format:?} の位置"
                );
                assert_eq!(
                    F::all()[format_index::<F>(Some(format.config_key()))],
                    format,
                    "{format:?} が往復すること"
                );
            }
        }
        check::<DocumentFormat>();
        check::<SpreadsheetFormat>();
        check::<PresentationFormat>();
        check::<DrawingFormat>();
    }
}
