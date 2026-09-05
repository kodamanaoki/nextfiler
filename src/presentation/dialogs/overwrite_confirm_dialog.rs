//! 上書き競合の確認ダイアログ（#801 で Explorer 風の比較 UI へ拡張）。
//!
//! # どこから出るか
//!
//! ローカル → ローカルのコピー/移動は `IFileOperation` に委ね、競合確認も OS 標準のもの
//! （置換 / スキップ / 情報を比較する）が出る（#576）。**このダイアログが出るのは自前で
//! 競合を解決する経路** —— クロス FS のストリーミングコピー、Graph（SharePoint /
//! OneDrive）の同一 FS 転送、WebDAV の同一サーバー転送 —— に限られる。
//!
//! # 何を見せるか
//!
//! 名前だけでは「どちらが新しいか」が分からないため、コピー元とコピー先のサイズ・更新日時を
//! 並べ、新しい方／大きい方に印を付ける。印は**文言**（「新しい」「大きい」）で示し、色は
//! その補助に留める —— ハイコントラストでは任意の色を持ち込めないため（#905）。
//!
//! 値を取れない FS もあるので、取れなかった行は空のまま置く（レイアウトを動かさないため、
//! 行そのものは常に確保する）。

use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetDlgCtrlID, GetDlgItem, HICON, MoveWindow, SM_CXICON, STM_SETICON, SendMessageW,
    SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::job_ui::{ConflictInfo, ConflictSide};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, scale_to_dpi,
};
use crate::presentation::dialogs::dialog_theme;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;

/// ユーザーが選択した上書き操作の結果。
///
/// 定義はドメイン層（`crate::domain::job_ui`）にあり、ここでは従来の参照パスを維持するため
/// 再エクスポートする。
pub use crate::domain::job_ui::OverwriteChoice;

const ID_HEADING: i32 = 101;
const ID_SKIP: i32 = 104;
const ID_KEEP_BOTH: i32 = 105;
const ID_APPLY_ALL: i32 = 106;

/// コピー元セクションのコントロール ID（アイコン / 見出し / サイズ / 更新日時）。
const ID_SRC: SectionIds = SectionIds {
    icon: 110,
    title: 111,
    size: 112,
    modified: 113,
};
/// コピー先セクションのコントロール ID。
const ID_DEST: SectionIds = SectionIds {
    icon: 120,
    title: 121,
    size: 122,
    modified: 123,
};

struct SectionIds {
    icon: i32,
    title: i32,
    size: i32,
    modified: i32,
}

/// BM_GETCHECK: チェックボックスの状態を取得するメッセージ
const BM_GETCHECK: u32 = 0x00F0;
/// BST_CHECKED: チェックされた状態
const BST_CHECKED: isize = 1;

/// SS_EDITCONTROL: STATIC で `\n` を改行として扱う。
const SS_EDITCONTROL: WINDOW_STYLE = WINDOW_STYLE(0x2000);
/// SS_ICON: STATIC をアイコン表示にする。
const SS_ICON: WINDOW_STYLE = WINDOW_STYLE(0x0003);
/// BS_AUTOCHECKBOX
const BS_AUTOCHECKBOX: WINDOW_STYLE = WINDOW_STYLE(3);
/// BS_DEFPUSHBUTTON: Enter で発火する既定ボタン。
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);

// レイアウト定数（96 DPI 基準）
/// このダイアログの幅。共通の `DIALOG_WIDTH`（400）ではボタンが 4 つ並ばない。
const DIALOG_WIDTH: i32 = 480;
const MARGIN: i32 = 16;
/// 見出し（2 行）の高さ。
const HEADING_HEIGHT: i32 = 36;
/// 見出し下端〜1 つ目のセクション上端。
const HEADING_GAP: i32 = 12;
/// セクション間の間隔。
const SECTION_GAP: i32 = 10;
/// セクション内の 1 行の高さ。
const LINE_HEIGHT: i32 = 20;
/// セクションの行数（見出し + サイズ + 更新日時）。
const SECTION_LINES: i32 = 3;
/// アイコン右端〜テキスト左端。
const ICON_TEXT_GAP: i32 = 12;
const CONTENT_BUTTON_MARGIN: i32 = 12;
const CHECKBOX_TOP_MARGIN: i32 = 12;
const CHECKBOX_HEIGHT: i32 = 20;
const CHECKBOX_BUTTON_MARGIN: i32 = 12;
const BUTTON_TOP_MARGIN: i32 = 12;
const BUTTON_BOTTOM_MARGIN: i32 = 12;

// ============================================================
// 比較（純粋関数）
// ============================================================

/// 競合した 2 つのうち、印を付ける側。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Source,
    Dest,
}

/// 更新日時が新しい側。どちらかが欠測、または「同時刻」なら `None`（印を付けない）。
///
/// **「同時刻」の幅は [`ConflictInfo::timestamp_tolerance`] が決める**（#1485）。FAT/exFAT の
/// 2 秒粒度やクラウド往復の丸めで生じたずれに「新しい」と付けると、内容が同じファイルを
/// 上書きするかどうかの判断で毎回誤った材料を見せることになる。判定そのものは
/// [`TimestampTolerance::is_newer`](crate::domain::timestamp_tolerance::TimestampTolerance::is_newer)
/// が単一ソースで、比較マーク（#861）・フォルダー同期（#940）と同じ規則になる。
pub(crate) fn newer_side(info: &ConflictInfo) -> Option<Side> {
    let (a, b) = (info.source.modified, info.dest.modified);
    let tolerance = info.timestamp_tolerance;
    if tolerance.is_newer(a, b) {
        Some(Side::Source)
    } else if tolerance.is_newer(b, a) {
        Some(Side::Dest)
    } else {
        None
    }
}

/// サイズが大きい側。どちらかが欠測、または同サイズなら `None`。
pub(crate) fn larger_side(info: &ConflictInfo) -> Option<Side> {
    let (a, b) = (info.source.size?, info.dest.size?);
    match a.cmp(&b) {
        std::cmp::Ordering::Greater => Some(Side::Source),
        std::cmp::Ordering::Less => Some(Side::Dest),
        std::cmp::Ordering::Equal => None,
    }
}

/// 「サイズ: 1.2 MB（大きい）」の 1 行。サイズを取れない側は `None`（行を空で置く）。
pub(crate) fn size_line(side: &ConflictSide, marked: bool) -> Option<String> {
    let value = crate::presentation::utils::format_size(side.size?);
    Some(with_marker(
        crate::fl!("confirmation-overwrite-size", value = value),
        marked.then(|| crate::fl!("confirmation-overwrite-marker-larger")),
    ))
}

/// 「更新日時: 2026/07/31 10:00（新しい）」の 1 行。書式は一覧・プレビューと揃える。
pub(crate) fn modified_line(side: &ConflictSide, marked: bool) -> Option<String> {
    let dt: chrono::DateTime<chrono::Local> = side.modified?.into();
    Some(with_marker(
        crate::fl!(
            "confirmation-overwrite-modified",
            value = dt.format("%Y/%m/%d %H:%M").to_string()
        ),
        marked.then(|| crate::fl!("confirmation-overwrite-marker-newer")),
    ))
}

fn with_marker(text: String, marker: Option<String>) -> String {
    match marker {
        Some(m) => crate::fl!("confirmation-overwrite-marked", text = text, marker = m),
        None => text,
    }
}

/// 見出しの本文（2 行）。
///
/// 名指しするのは**宛先にある実物**（#1186）。「コピー先には "X" が既に存在します」の主語は
/// そこに在るファイルなので、コピー元の名前を置くと文そのものが偽になる —— Box へ
/// `Test.txt` をコピーして `tèst.txt` に当たったとき、宛先に `Test.txt` は無い。
pub(crate) fn heading_text(conflict: &ConflictInfo) -> String {
    crate::fl!(
        "confirmation-overwrite-message",
        name = safe_name(conflict.dest_name())
    )
}

/// 画面に出す名前（#1987）。双方向制御文字は `<U+202E>` の綴りへ開く。
///
/// **アイコンを引く [`SectionSpec::name`] には通さない**。あちらは名前を
/// `SHGetFileInfoW` へ渡して種別アイコンを解決する材料で、綴りを開くと拡張子の前に
/// 別の文字列が挟まる。ここで開くのは、利用者が**上書きするかを決める文**だけ。
fn safe_name(name: &str) -> String {
    crate::domain::suspicious_name::display_safe(name).into_owned()
}

/// セクションの見出し。名前が畳まれて食い違うときだけ実名を添える（#1186）。
///
/// 普通の同名衝突（大多数）では従来どおり「コピー元」「コピー先（既存）」だけを出す。常に
/// 添えると、名前が一致していることを見出しの繰り返しで語るだけになる。
pub(crate) fn section_title(label: String, name: &str, differ: bool) -> String {
    if differ {
        crate::fl!(
            "confirmation-overwrite-section-named",
            label = label,
            name = safe_name(name)
        )
    } else {
        label
    }
}

// ============================================================
// レイアウト
// ============================================================

/// セクション 1 つの高さ。アイコンが行の合計より高い DPI でも欠けないよう大きい方を採る。
fn section_height(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    (scale(LINE_HEIGHT) * SECTION_LINES).max(icon_size)
}

/// `index` 番目（0 = コピー元, 1 = コピー先）のセクション上端。
fn section_y(index: i32, icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(MARGIN + HEADING_HEIGHT + HEADING_GAP)
        + index * (section_height(icon_size, scale) + scale(SECTION_GAP))
}

fn text_x(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(MARGIN) + icon_size + scale(ICON_TEXT_GAP)
}

fn text_width(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH) - text_x(icon_size, scale) - scale(MARGIN)
}

fn heading_width(scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH - MARGIN * 2)
}

fn calc_content_bottom(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    section_y(1, icon_size, scale) + section_height(icon_size, scale)
}

fn calc_checkbox_y(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_content_bottom(icon_size, scale) + scale(CHECKBOX_TOP_MARGIN)
}

fn calc_button_area_top(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    if multi {
        calc_checkbox_y(icon_size, scale) + scale(CHECKBOX_HEIGHT) + scale(CHECKBOX_BUTTON_MARGIN)
    } else {
        calc_content_bottom(icon_size, scale) + scale(CONTENT_BUTTON_MARGIN)
    }
}

fn calc_dialog_height(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_button_area_top(icon_size, multi, scale)
        + scale(BUTTON_TOP_MARGIN)
        + scale(BUTTON_HEIGHT)
        + scale(BUTTON_BOTTOM_MARGIN)
}

/// 「以降に適用」を出すときのボタン並び（左から）。出さないときはスキップを落とす。
fn button_ids(multi: bool) -> Vec<i32> {
    use crate::presentation::constants::id as const_id;
    if multi {
        vec![const_id::ID_OK, ID_SKIP, ID_KEEP_BOTH, const_id::ID_CANCEL]
    } else {
        // 単一項目では「スキップ」と「キャンセル」の結果が変わらないため出さない（従来同様）。
        vec![const_id::ID_OK, ID_KEEP_BOTH, const_id::ID_CANCEL]
    }
}

/// ボタンのラベル。
///
/// `ID_OK` に共通の「OK」を使わないのが要点で、3〜4 択のダイアログでは押した結果が伝わらない。
fn button_label(id: i32) -> String {
    use crate::presentation::constants::id as const_id;
    match id {
        const_id::ID_OK => crate::fl!("confirmation-overwrite-overwrite"),
        ID_SKIP => crate::fl!("confirmation-overwrite-skip"),
        ID_KEEP_BOTH => crate::fl!("confirmation-overwrite-keep-both"),
        _ => crate::fl!("common-cancel"),
    }
}

// ============================================================
// アイコン
// ============================================================

/// 名前（拡張子）と種別だけからシェルアイコンを得る。
///
/// `SHGFI_USEFILEATTRIBUTES` を付けるので実体は要らない —— クラウドやアーカイブの中など、
/// ローカルに無い項目でも同じ絵が出る。戻り値は呼び出し側が `DestroyIcon` すること。
fn shell_icon(name: &str, is_dir: bool, size: i32) -> Option<HICON> {
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
    };
    use windows::Win32::UI::Shell::{
        SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CopyImage, IMAGE_ICON, LR_COPYDELETEORG};
    use windows::core::{HSTRING, PCWSTR};

    unsafe {
        let name_w = HSTRING::from(name);
        let mut info: SHFILEINFOW = std::mem::zeroed();
        let attrs = if is_dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        let ok = SHGetFileInfoW(
            PCWSTR(name_w.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(attrs.0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
        );
        if ok == 0 || info.hIcon.is_invalid() {
            return None;
        }
        // 32px 固定で返ってくるので、DPI に合わせて作り直す。`LR_COPYDELETEORG` が元を消すため
        // 二重解放にならない（ここで得た `hIcon` は共有アイコンではなく所有物）。
        let handle = windows::Win32::Foundation::HANDLE(info.hIcon.0);
        match CopyImage(handle, IMAGE_ICON, size, size, LR_COPYDELETEORG) {
            Ok(resized) => Some(HICON(resized.0)),
            // 作り直せなければ元のサイズのまま使う。
            Err(_) => Some(info.hIcon),
        }
    }
}

// ============================================================
// ダイアログ本体
// ============================================================

/// セクション 1 つを組み立てるのに要る材料一式。
struct SectionSpec<'a> {
    ids: &'a SectionIds,
    title: String,
    side: &'a ConflictSide,
    /// **この側の**ファイル名（アイコンの解決に使う）。畳んで検出した競合ではコピー元と
    /// コピー先で違う（#1186）。
    name: &'a str,
    /// この側がサイズで勝っているか。
    larger: bool,
    /// この側が更新日時で勝っているか。
    newer: bool,
    /// 0 = コピー元, 1 = コピー先。
    index: i32,
}

/// コピー元・コピー先の 2 セクションぶんの材料を、比較結果込みで組み立てる。
fn section_specs(conflict: &ConflictInfo) -> Vec<SectionSpec<'_>> {
    let larger = larger_side(conflict);
    let newer = newer_side(conflict);
    let differ = conflict.names_differ();
    [Side::Source, Side::Dest]
        .into_iter()
        .enumerate()
        .map(|(index, which)| {
            let name = section_name(conflict, which);
            SectionSpec {
                ids: match which {
                    Side::Source => &ID_SRC,
                    Side::Dest => &ID_DEST,
                },
                title: section_title(
                    match which {
                        Side::Source => crate::fl!("confirmation-overwrite-source"),
                        Side::Dest => crate::fl!("confirmation-overwrite-dest"),
                    },
                    name,
                    differ,
                ),
                side: match which {
                    Side::Source => &conflict.source,
                    Side::Dest => &conflict.dest,
                },
                name,
                larger: larger == Some(which),
                newer: newer == Some(which),
                index: index as i32,
            }
        })
        .collect()
}

/// その側の実名。畳んで検出した競合では両側で違う（#1186）。
fn section_name(conflict: &ConflictInfo, which: Side) -> &str {
    match which {
        Side::Source => &conflict.name,
        Side::Dest => conflict.dest_name(),
    }
}

struct DialogState {
    result: OverwriteChoice,
    conflict: ConflictInfo,
    h_font: HFONT,
    owned_font: Option<HFONT>, // DPI変更時に生成したフォント（on_destroyで解放）
    show_checkbox: bool,
    icon_size: i32,
    /// STM_SETICON で持たせた HICON。`on_destroy` で解放する。
    icons: Vec<HICON>,
    /// 強調表示するラベルのコントロール ID（新しい方 / 大きい方）。
    emphasis_ids: Vec<i32>,
    dpi: u32,
}

impl DialogState {
    /// コントロール `id` を強調するなら、渡された配色の強調色を返す。
    ///
    /// 配色を**引数で受け取る**のが要点。`dialog_theme::palette_for` をここで呼び直すと、
    /// 素の STATIC には作成時のモードが焼き付いていないため現在のシステム設定へ落ち、
    /// 開いたままテーマを切り替えたときに強調文字だけが別配色へ移る（PR#1149 レビュー指摘）。
    fn emphasis_color(&self, id: i32, palette: &dialog_theme::DialogPalette) -> Option<COLORREF> {
        self.emphasis_ids.contains(&id).then_some(palette.emphasis)
    }

    /// 強調するラベル ID を競合情報から決める。
    fn emphasis_ids(conflict: &ConflictInfo) -> Vec<i32> {
        let mut ids = Vec::new();
        match larger_side(conflict) {
            Some(Side::Source) => ids.push(ID_SRC.size),
            Some(Side::Dest) => ids.push(ID_DEST.size),
            None => {}
        }
        match newer_side(conflict) {
            Some(Side::Source) => ids.push(ID_SRC.modified),
            Some(Side::Dest) => ids.push(ID_DEST.modified),
            None => {}
        }
        ids
    }

    /// セクション 1 つ（アイコン + 見出し + サイズ + 更新日時）を作る。
    unsafe fn create_section(
        window: HWND,
        spec: &SectionSpec,
        icon_size: i32,
        dpi: u32,
    ) -> anyhow::Result<Option<HICON>> {
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let top = section_y(spec.index, icon_size, &scale);
        let x = text_x(icon_size, &scale);
        let w = text_width(icon_size, &scale);
        let line_h = scale(LINE_HEIGHT);

        let icon = ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | SS_ICON)
            .rect_raw(scale(MARGIN), top, icon_size, icon_size)
            .id(spec.ids.icon)
            .build()?;
        let hicon = shell_icon(spec.name, spec.side.is_dir, icon_size);
        if let Some(h) = hicon {
            unsafe {
                SendMessageW(
                    icon,
                    STM_SETICON,
                    Some(windows::Win32::Foundation::WPARAM(h.0 as usize)),
                    None,
                );
            }
        }

        // 取れなかった行は空文字列で置く。行そのものを消すとレイアウトが片側だけ縮む。
        for (row, (id, text)) in [
            (spec.ids.title, spec.title.to_string()),
            (
                spec.ids.size,
                size_line(spec.side, spec.larger).unwrap_or_default(),
            ),
            (
                spec.ids.modified,
                modified_line(spec.side, spec.newer).unwrap_or_default(),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            ControlBuilder::new(window, dpi)
                .text(&text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(x, top + row as i32 * line_h, w, line_h)
                .id(id)
                .build()?;
        }

        Ok(hicon)
    }

    unsafe fn create_controls(
        window: HWND,
        conflict: &ConflictInfo,
        h_font: HFONT,
        show_checkbox: bool,
        dpi: u32,
    ) -> anyhow::Result<(i32, Vec<HICON>)> {
        use crate::presentation::constants::id as const_id;
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };

        // 見出し（SS_EDITCONTROL で `\n` を改行として扱う）
        ControlBuilder::new(window, dpi)
            .text(&heading_text(conflict))
            .style(WS_CHILD | WS_VISIBLE | SS_EDITCONTROL)
            .rect_raw(
                scale(MARGIN),
                scale(MARGIN),
                heading_width(&scale),
                scale(HEADING_HEIGHT),
            )
            .id(ID_HEADING)
            .build()?;

        let mut icons = Vec::new();
        for spec in section_specs(conflict) {
            icons.extend(unsafe { Self::create_section(window, &spec, icon_size, dpi) }?);
        }

        // 「以降に適用」チェックボックス（複数ファイル操作時のみ）
        if show_checkbox {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&crate::fl!("confirmation-overwrite-apply-to-all"))
                .style(WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX)
                .rect_raw(
                    scale(MARGIN),
                    calc_checkbox_y(icon_size, &scale),
                    heading_width(&scale),
                    scale(CHECKBOX_HEIGHT),
                )
                .id(ID_APPLY_ALL)
                .build()?;
        }

        let button_y =
            calc_button_area_top(icon_size, show_checkbox, &scale) + scale(BUTTON_TOP_MARGIN);
        let ids = button_ids(show_checkbox);
        let x_positions =
            DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), ids.len() as i32, dpi);
        let btn_w = scale(BUTTON_WIDTH);
        let btn_h = scale(BUTTON_HEIGHT);

        // ボタンは全部ここで作る。共通の `create_ok_cancel_buttons` は使わない——選択肢が
        // 3〜4 つあるダイアログで既定ラベルの「OK」は何が起きるか伝えない（実機で確認）。
        // ヘルパーを使わなくても Tab 巡回からは外れない——`WS_TABSTOP` は
        // `ControlBuilder` がクラスから付ける（#1665 / #1682）。矢印キーでは帯の中だけを
        // 行き来する（2 個目以降が同じ群に属することを宣言する。#1697）。
        for (i, id) in ids.iter().enumerate() {
            // 既定ボタン（Enter で発火）は上書き。
            let style = if *id == const_id::ID_OK {
                WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON
            } else {
                WS_CHILD | WS_VISIBLE
            };
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&button_label(*id))
                .style(style)
                .rect_raw(x_positions[i], button_y, btn_w, btn_h)
                .id(*id);
            if i == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(window, &font_target_ids(show_checkbox), h_font);

        Ok((icon_size, icons))
    }

    fn is_apply_all_checked(window: HWND) -> bool {
        unsafe {
            GetDlgItem(Some(window), ID_APPLY_ALL)
                .ok()
                .is_some_and(|ctrl| {
                    SendMessageW(
                        ctrl,
                        BM_GETCHECK,
                        Some(windows::Win32::Foundation::WPARAM(0)),
                        Some(windows::Win32::Foundation::LPARAM(0)),
                    )
                    .0 == BST_CHECKED
                })
        }
    }
}

/// フォントを配るコントロール ID 一式（アイコンは除く）。
fn font_target_ids(show_checkbox: bool) -> Vec<i32> {
    use crate::presentation::constants::id as const_id;
    let mut ids = vec![
        ID_HEADING,
        ID_SRC.title,
        ID_SRC.size,
        ID_SRC.modified,
        ID_DEST.title,
        ID_DEST.size,
        ID_DEST.modified,
        ID_KEEP_BOTH,
        const_id::ID_OK,
        const_id::ID_CANCEL,
    ];
    if show_checkbox {
        ids.push(ID_APPLY_ALL);
        ids.push(ID_SKIP);
    }
    ids
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (conflict, h_font, show_checkbox, dpi) = (
            self.conflict.clone(),
            self.h_font,
            self.show_checkbox,
            self.dpi,
        );
        match unsafe { Self::create_controls(window, &conflict, h_font, show_checkbox, dpi) } {
            Ok((icon_size, icons)) => {
                self.icon_size = icon_size;
                self.icons = icons;
                LRESULT(0)
            }
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                LRESULT(-1)
            }
        }
    }

    fn ctl_text_color(&self, ctl: HWND, palette: &dialog_theme::DialogPalette) -> Option<COLORREF> {
        self.emphasis_color(unsafe { GetDlgCtrlID(ctl) }, palette)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let scale = |v: i32| scale_to_dpi(v, new_dpi);
        let new_icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, new_dpi) };
        self.icon_size = new_icon_size;

        unsafe {
            // ダイアログ本体を推奨サイズ・位置へ移動
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                    0x0004 | 0x0010, // SWP_NOZORDER | SWP_NOACTIVATE
                ),
            );

            // フォントを新 DPI サイズで再生成して全コントロールへ適用
            if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
                if let Some(old) = self.owned_font.take() {
                    let _ = DeleteObject(old.into());
                }
                self.owned_font = Some(new_font);
                self.h_font = new_font;
                DialogHelper::apply_font_to_controls(
                    window,
                    &font_target_ids(self.show_checkbox),
                    new_font,
                );
            }

            // 見出しを再配置
            if let Ok(heading) = GetDlgItem(Some(window), ID_HEADING) {
                let _ = MoveWindow(
                    heading,
                    scale(MARGIN),
                    scale(MARGIN),
                    heading_width(&scale),
                    scale(HEADING_HEIGHT),
                    true,
                );
            }

            // アイコンを新 DPI サイズでロードし直し、セクションを再配置
            let old_icons = std::mem::take(&mut self.icons);
            for (index, (ids, which)) in [(&ID_SRC, Side::Source), (&ID_DEST, Side::Dest)]
                .into_iter()
                .enumerate()
            {
                let index = index as i32;
                let top = section_y(index, new_icon_size, &scale);
                let side = match which {
                    Side::Source => &self.conflict.source,
                    Side::Dest => &self.conflict.dest,
                };
                // アイコンはその側の実名から引く（#1186）。畳んだ違いは拡張子を変えないので
                // 絵は同じになるが、名前と絵の出所を食い違わせない。
                let name = section_name(&self.conflict, which);
                if let Ok(icon_ctrl) = GetDlgItem(Some(window), ids.icon) {
                    if let Some(h) = shell_icon(name, side.is_dir, new_icon_size) {
                        SendMessageW(
                            icon_ctrl,
                            STM_SETICON,
                            Some(windows::Win32::Foundation::WPARAM(h.0 as usize)),
                            None,
                        );
                        self.icons.push(h);
                    }
                    let _ = MoveWindow(
                        icon_ctrl,
                        scale(MARGIN),
                        top,
                        new_icon_size,
                        new_icon_size,
                        true,
                    );
                }
                let x = text_x(new_icon_size, &scale);
                let w = text_width(new_icon_size, &scale);
                let line_h = scale(LINE_HEIGHT);
                for (row, id) in [ids.title, ids.size, ids.modified].into_iter().enumerate() {
                    if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                        let _ = MoveWindow(ctrl, x, top + row as i32 * line_h, w, line_h, true);
                    }
                }
            }
            // 差し替え済みの旧アイコンを解放する（STM_SETICON は所有権を移さない）。
            for icon in old_icons {
                let _ = DestroyIcon(icon);
            }

            // チェックボックスを再配置
            if self.show_checkbox
                && let Ok(cb) = GetDlgItem(Some(window), ID_APPLY_ALL)
            {
                let _ = MoveWindow(
                    cb,
                    scale(MARGIN),
                    calc_checkbox_y(new_icon_size, &scale),
                    heading_width(&scale),
                    scale(CHECKBOX_HEIGHT),
                    true,
                );
            }

            // ボタンを再配置
            let button_y = calc_button_area_top(new_icon_size, self.show_checkbox, &scale)
                + scale(BUTTON_TOP_MARGIN);
            let btn_w = scale(BUTTON_WIDTH);
            let btn_h = scale(BUTTON_HEIGHT);
            let ids = button_ids(self.show_checkbox);
            let x_positions = DialogHelper::calc_right_aligned_buttons(
                scale(DIALOG_WIDTH),
                ids.len() as i32,
                new_dpi,
            );
            for (i, id) in ids.iter().enumerate() {
                if let Ok(btn) = GetDlgItem(Some(window), *id) {
                    let _ = MoveWindow(btn, x_positions[i], button_y, btn_w, btn_h, true);
                }
            }

            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        // 子より先にアイコンを壊さないよう、まず STATIC から外してから解放する
        // （`STM_SETICON` は所有権を移さないので解放はこちらの責務）。
        for ids in [&ID_SRC, &ID_DEST] {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ids.icon) } {
                unsafe {
                    SendMessageW(
                        ctrl,
                        STM_SETICON,
                        Some(windows::Win32::Foundation::WPARAM(0)),
                        None,
                    );
                }
            }
        }
        for icon in std::mem::take(&mut self.icons) {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        // チェックボックスのクリックは状態変更のみで、ダイアログを閉じない
        if id == ID_APPLY_ALL {
            return LRESULT(0);
        }
        let apply_all = self.show_checkbox && Self::is_apply_all_checked(window);
        self.result = match id {
            const_id::ID_OK => {
                if apply_all {
                    OverwriteChoice::OverwriteAll
                } else {
                    OverwriteChoice::Overwrite
                }
            }
            ID_SKIP => {
                if apply_all {
                    OverwriteChoice::SkipAll
                } else {
                    OverwriteChoice::Skip
                }
            }
            ID_KEEP_BOTH => {
                if apply_all {
                    OverwriteChoice::KeepBothAll
                } else {
                    OverwriteChoice::KeepBoth
                }
            }
            _ => OverwriteChoice::Cancel,
        };
        DialogHelper::restore_parent_and_close(window);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let scale = |v: i32| scale_to_dpi(v, self.dpi);
        Some(calc_button_area_top(
            self.icon_size,
            self.show_checkbox,
            &scale,
        ))
    }
}

pub struct OverwriteConfirmDialog {
    parent: HWND,
}

impl OverwriteConfirmDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 上書き確認ダイアログを表示する。
    ///
    /// - `conflict`: 競合したファイル名と、コピー元・コピー先の比較材料
    /// - `show_all_buttons`: 複数ファイル操作中は `true`（「以降に適用」とスキップを表示）
    pub fn show(
        &self,
        conflict: &ConflictInfo,
        h_font: HFONT,
        show_all_buttons: bool,
    ) -> OverwriteChoice {
        let class_name = w!("NextFilerOverwriteConfirmDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };
        let dialog_height = calc_dialog_height(icon_size, show_all_buttons, &scale);

        // h_font が null なら既定ダイアログフォント（Body 14px）を生成して他のダイアログと統一する
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = if let Some(f) = &initial_font {
            *f
        } else {
            h_font
        };

        let show_checkbox = show_all_buttons;
        let state = Rc::new(RefCell::new(DialogState {
            result: OverwriteChoice::Cancel,
            emphasis_ids: DialogState::emphasis_ids(conflict),
            conflict: conflict.clone(),
            h_font: effective_font,
            owned_font: None, // DPI変更時に生成したフォントのみここで管理
            show_checkbox,
            icon_size: 0,      // on_create で更新される
            icons: Vec::new(), // on_create で更新される
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = crate::fl!("confirmation-overwrite-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: scale(DIALOG_WIDTH),
                height: dialog_height,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return OverwriteChoice::Cancel;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        // show() で生成した初期フォントを解放する
        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Once;
    use std::time::{Duration, SystemTime};

    static INIT: Once = Once::new();

    /// 文言そのものを見るテスト用に Fluent を立ち上げる。
    ///
    /// 未初期化のままだと `fl!` はメッセージ ID をそのまま返すため、`{$name}` が展開されず
    /// 「どの名前が載ったか」を検査できない（ID 同士の比較になって常に通ってしまう）。
    /// ロケールは実行環境まかせだが、検査するのは差し込んだ**名前**なので ja / en を問わない。
    fn setup() {
        INIT.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });
    }

    fn side(size: Option<u64>, secs_from_epoch: Option<u64>) -> ConflictSide {
        ConflictSide {
            size,
            modified: secs_from_epoch.map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
            is_dir: false,
        }
    }

    #[test]
    fn newer_side_prefers_the_later_timestamp() {
        let info = ConflictInfo::new("a.txt", side(None, Some(200)), side(None, Some(100)));
        assert_eq!(newer_side(&info), Some(Side::Source));
        let info = ConflictInfo::new("a.txt", side(None, Some(100)), side(None, Some(200)));
        assert_eq!(newer_side(&info), Some(Side::Dest));
    }

    #[test]
    fn newer_side_is_none_when_equal_or_missing() {
        // 同時刻はどちらも「新しく」ない。片側でも欠測なら比較できない。
        let equal = ConflictInfo::new("a.txt", side(None, Some(100)), side(None, Some(100)));
        assert_eq!(newer_side(&equal), None);
        let missing = ConflictInfo::new("a.txt", side(None, Some(100)), side(None, None));
        assert_eq!(newer_side(&missing), None);
    }

    /// 印は許容誤差を**超えた**差にだけ付く（#1485）。
    ///
    /// 既定（2 秒）で 1 秒差が印なしになり、`0` を刻むと同じ 1 秒差に印が付く——**両向き**を
    /// 見るのは、`newer_side` が `is_newer` を 2 回（順・逆）呼ぶ形で、片側だけ許容差に通しても
    /// 順方向しか見ないテストは緑のまま通るため。
    #[test]
    fn the_newer_marker_follows_the_tolerance() {
        use crate::domain::timestamp_tolerance::TimestampTolerance;

        // 既定の 2 秒。1 秒差はどちらにも印が付かない。
        let within = ConflictInfo::new("a.txt", side(None, Some(101)), side(None, Some(100)));
        assert_eq!(newer_side(&within), None);
        let within_dest = ConflictInfo::new("a.txt", side(None, Some(100)), side(None, Some(101)));
        assert_eq!(newer_side(&within_dest), None);

        // 厳密比較を刻むと、同じ 1 秒差に印が付く。
        let strict = within
            .clone()
            .with_timestamp_tolerance(TimestampTolerance::STRICT);
        assert_eq!(newer_side(&strict), Some(Side::Source));
        let strict_dest = within_dest
            .clone()
            .with_timestamp_tolerance(TimestampTolerance::STRICT);
        assert_eq!(newer_side(&strict_dest), Some(Side::Dest));

        // 許容差を超えれば既定でも付く。
        let beyond = ConflictInfo::new("a.txt", side(None, Some(103)), side(None, Some(100)));
        assert_eq!(newer_side(&beyond), Some(Side::Source));
    }

    #[test]
    fn larger_side_prefers_the_bigger_size() {
        let info = ConflictInfo::new("a.txt", side(Some(20), None), side(Some(10), None));
        assert_eq!(larger_side(&info), Some(Side::Source));
        let info = ConflictInfo::new("a.txt", side(Some(10), None), side(Some(20), None));
        assert_eq!(larger_side(&info), Some(Side::Dest));
    }

    #[test]
    fn larger_side_is_none_when_equal_or_missing() {
        let equal = ConflictInfo::new("a.txt", side(Some(10), None), side(Some(10), None));
        assert_eq!(larger_side(&equal), None);
        // フォルダーは `size` を持たない（`ConflictSide::of` が `None` にする）。
        let missing = ConflictInfo::new("a.txt", side(Some(10), None), side(None, None));
        assert_eq!(larger_side(&missing), None);
    }

    #[test]
    fn lines_are_omitted_when_the_value_is_missing() {
        // 取れなかったフィールドの行は空になる（行そのものは残してレイアウトを動かさない）。
        assert!(size_line(&side(None, None), false).is_none());
        assert!(modified_line(&side(None, None), false).is_none());
        assert!(size_line(&side(Some(1), None), false).is_some());
        assert!(modified_line(&side(None, Some(1)), false).is_some());
    }

    #[test]
    fn emphasis_targets_only_the_winning_labels() {
        // 大きいのはコピー元、新しいのはコピー先、というときにそれぞれの行だけが強調される。
        let info = ConflictInfo::new(
            "a.txt",
            side(Some(20), Some(100)),
            side(Some(10), Some(200)),
        );
        let ids = DialogState::emphasis_ids(&info);
        assert!(ids.contains(&ID_SRC.size));
        assert!(ids.contains(&ID_DEST.modified));
        assert!(!ids.contains(&ID_DEST.size));
        assert!(!ids.contains(&ID_SRC.modified));
    }

    #[test]
    fn emphasis_is_empty_without_comparable_metadata() {
        assert!(DialogState::emphasis_ids(&ConflictInfo::named("a.txt")).is_empty());
    }

    /// `emphasis_color` を試すためだけの最小の状態（窓は作らない）。
    fn state_for(conflict: &ConflictInfo) -> DialogState {
        DialogState {
            result: OverwriteChoice::Cancel,
            emphasis_ids: DialogState::emphasis_ids(conflict),
            conflict: conflict.clone(),
            h_font: HFONT(std::ptr::null_mut()),
            owned_font: None,
            show_checkbox: false,
            icon_size: 0,
            icons: Vec::new(),
            dpi: 96,
        }
    }

    #[test]
    fn the_emphasis_color_comes_from_the_palette_it_is_given() {
        // 渡された配色をそのまま使うこと。ここで `palette_for` を呼び直す実装に戻すと、
        // 素の STATIC にはモードが焼き付いていないため現在のシステム設定へ落ち、開いたまま
        // テーマを切り替えたときに強調文字だけが別配色へ移る（PR#1149 レビュー指摘）。
        let info = ConflictInfo::new(
            "a.txt",
            side(Some(20), Some(100)),
            side(Some(10), Some(200)),
        );
        let state = state_for(&info);

        // 明暗どちらの配色を渡しても、その配色の強調色が返ること。
        for is_dark in [true, false] {
            let palette = dialog_theme::palette_of(is_dark);
            assert_eq!(
                state.emphasis_color(ID_SRC.size, &palette),
                Some(palette.emphasis),
                "is_dark={is_dark}: 大きい側は強調する"
            );
            assert_eq!(
                state.emphasis_color(ID_DEST.modified, &palette),
                Some(palette.emphasis),
                "is_dark={is_dark}: 新しい側は強調する"
            );
            // 負けた行と、そもそも強調対象でない行（見出し・アイコン）は既定色のまま。
            assert_eq!(state.emphasis_color(ID_DEST.size, &palette), None);
            assert_eq!(state.emphasis_color(ID_SRC.modified, &palette), None);
            assert_eq!(state.emphasis_color(ID_HEADING, &palette), None);
        }
    }

    /// 畳んで検出した競合（Box の `Test.txt` → `tèst.txt`、#1186）。
    fn folded() -> ConflictInfo {
        ConflictInfo::new("Test.txt", side(Some(10), None), side(Some(20), None))
            .with_dest_name("tèst.txt")
    }

    #[test]
    fn each_section_carries_its_own_name() {
        // 畳んで検出した競合では、コピー元とコピー先で名前の表記が違う。両セクションへ同じ
        // 名前を配ると、上書きで消えるファイル（`tèst.txt`）の名前がどこにも出ない。
        setup();
        let info = folded();
        let specs = section_specs(&info);
        assert_eq!(specs[0].name, "Test.txt", "コピー元は書こうとしている名前");
        assert_eq!(specs[1].name, "tèst.txt", "コピー先は実在する項目の名前");
        // 見出しにも実名が載る（アイコンの解決だけに使われて終わらないこと）。
        assert!(specs[0].title.contains("Test.txt"), "{}", specs[0].title);
        assert!(specs[1].title.contains("tèst.txt"), "{}", specs[1].title);
        // 取り違えの検出: それぞれ相手側の名前を持ち込んでいない。
        assert!(!specs[0].title.contains("tèst.txt"));
        assert!(!specs[1].title.contains("Test.txt"));
    }

    #[test]
    fn a_plain_conflict_keeps_the_bare_section_titles() {
        // 畳まずに一致した普通の衝突では見た目を変えない（名前は見出しが 1 度言えば足りる）。
        setup();
        let plain = ConflictInfo::new("a.txt", side(Some(10), None), side(Some(20), None))
            .with_dest_name("a.txt");
        for info in [plain, ConflictInfo::named("a.txt")] {
            let specs = section_specs(&info);
            assert_eq!(specs[0].title, crate::fl!("confirmation-overwrite-source"));
            assert_eq!(specs[1].title, crate::fl!("confirmation-overwrite-dest"));
        }
    }

    #[test]
    fn the_heading_names_what_actually_sits_at_the_destination() {
        // 「コピー先には "X" が既に存在します」の X は宛先の実物。コピー元の名前を置くと、
        // そのフォルダーに存在しないファイル名を名指しすることになる（#1186 の現象そのもの）。
        setup();
        let heading = heading_text(&folded());
        assert!(heading.contains("tèst.txt"), "{heading}");
        assert!(!heading.contains("Test.txt"), "{heading}");
        // 実名を取れなかった経路では従来どおり 1 つの名前で尋ねる。
        assert!(heading_text(&ConflictInfo::named("a.txt")).contains("a.txt"));
    }

    /// #1987: 上書きするかを尋ねる文の中で、双方向制御文字を開く。
    ///
    /// ここは利用者が**上書きを許すかどうかを決める最後の画面**で、`photo\u{202E}gnp.exe` が
    /// 「`photoexe.png` を上書きしますか」と読めてしまうと、色分け（#1372）が一覧で出した
    /// 警告がここで無効になる。アイコン解決に使う [`SectionSpec::name`] は開かない
    /// （`SHGetFileInfoW` へ渡す材料なので実名のまま）——両方を 1 つのテストで見る。
    #[test]
    fn the_confirmation_text_opens_bidi_controls() {
        setup();
        let info = ConflictInfo::named("photo\u{202E}gnp.exe");

        let heading = heading_text(&info);
        assert!(heading.contains("photo<U+202E>gnp.exe"), "{heading}");
        assert!(!heading.contains('\u{202E}'), "制御文字が残っている");

        let named = section_title("コピー先".to_string(), "photo\u{202E}gnp.exe", true);
        assert!(named.contains("photo<U+202E>gnp.exe"), "{named}");

        let specs = section_specs(&info);
        assert_eq!(
            specs[0].name, "photo\u{202E}gnp.exe",
            "アイコン解決に渡す名前まで開いている"
        );
    }

    #[test]
    fn skip_is_offered_only_for_multi_item_operations() {
        // 単一項目ではスキップとキャンセルの結果が変わらないので出さない（従来の挙動）。
        assert!(!button_ids(false).contains(&ID_SKIP));
        assert!(button_ids(true).contains(&ID_SKIP));
        // 「両方残す」は単一項目でも意味があるので常に出す（#801）。
        assert!(button_ids(false).contains(&ID_KEEP_BOTH));
        assert!(button_ids(true).contains(&ID_KEEP_BOTH));
    }

    #[test]
    fn the_primary_button_says_what_it_does() {
        // 実機で確認した指摘: 3〜4 択のダイアログで既定ラベルの「OK」だと、押した結果が
        // 伝わらない。主ボタンは「上書き」であること。
        let primary = button_label(crate::presentation::constants::id::ID_OK);
        assert_ne!(primary, crate::fl!("common-ok"));
        assert_eq!(primary, crate::fl!("confirmation-overwrite-overwrite"));
        // 並べる全ボタンにラベルがあること（取りこぼすと無地のボタンが出る）。
        for id in button_ids(true) {
            assert!(!button_label(id).is_empty(), "id={id} のラベルが空");
        }
    }

    #[test]
    fn every_button_fits_the_dialog_width() {
        // 4 ボタン（複数選択時）が右揃えで収まること。左端が負になると見切れる。
        let scale = |v: i32| v;
        let xs = DialogHelper::calc_right_aligned_buttons(DIALOG_WIDTH, 4, 96);
        assert!(xs[0] >= scale(MARGIN), "左端がマージンを割っている: {xs:?}");
    }

    /// 検証用のダイアログ相当。実物と同じく `#32770` ではないただの窓で、
    /// `IsDialogMessageW` が見るのはクラスではなく子のスタイルなので、これで足りる。
    fn host() -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_CLIPCHILDREN};
        use windows::core::PCWSTR;
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない")
    }

    /// `IsDialogMessageW` が Tab で次のコントロールを決めるのに使うのと同じ関数。
    fn next_tab_item(host: HWND, from: HWND) -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::GetNextDlgTabItem;
        unsafe { GetNextDlgTabItem(host, Some(from), false) }.expect("巡回先を取れない")
    }

    /// このダイアログはボタンを自前で作る（3〜4 択なので共通ヘルパーのラベルが使えない）ため、
    /// `WS_TABSTOP` を落としてもヘルパー側の検査には掛からない。独立に測る（#1665）。
    #[test]
    fn every_choice_is_reachable_by_tab() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let host = host();
        let conflict = ConflictInfo::named("a.txt");
        let (_, icons) = unsafe {
            DialogState::create_controls(host, &conflict, HFONT(std::ptr::null_mut()), true, 96)
        }
        .expect("コントロールを作れない");

        let control = |id: i32| unsafe { GetDlgItem(Some(host), id) }.expect("コントロールが無い");

        // 巡回は生成順（Z オーダー）に従う: 「以降に適用」→ 上書き → スキップ → 別名 → キャンセル。
        let mut ring = vec![control(ID_APPLY_ALL)];
        ring.extend(button_ids(true).into_iter().map(control));

        for (i, from) in ring.iter().enumerate() {
            let expected = ring[(i + 1) % ring.len()];
            assert_eq!(
                next_tab_item(host, *from),
                expected,
                "巡回の {i} 番目から次へ回れない（WS_TABSTOP の欠落）"
            );
        }

        unsafe {
            for icon in icons {
                let _ = DestroyIcon(icon);
            }
            let _ = DestroyWindow(host);
        }
    }

    #[test]
    fn the_dialog_grows_when_the_checkbox_is_shown() {
        let scale = |v: i32| v;
        let without = calc_dialog_height(32, false, &scale);
        let with = calc_dialog_height(32, true, &scale);
        assert!(with > without);
        // ボタン帯はコンテンツより下（帯の塗り分けが本文へ食い込まない）。
        assert!(calc_button_area_top(32, true, &scale) > calc_content_bottom(32, &scale));
    }
}
