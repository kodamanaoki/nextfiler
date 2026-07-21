//! 一括リネームダイアログ（#935、親 #43）。
//!
//! 上段でルール（検索→置換・検索モード・大文字小文字・拡張子スコープ）を編集し、下段の
//! ListView に「対象名 / 新しい名前 / 状態」をリアルタイムでプレビューする。ルールの構築と
//! プランの算出は [`crate::application::batch_rename`] の [`build_replace_rule`] /
//! [`build_plan`] に委ね、本ダイアログは入力の収集と結果の描画だけを担う。
//!
//! 衝突（バッチ内重複・既存ファイル・無効名）の行は赤字で描画し、衝突が 1 件でもある間、
//! または変更対象が 0 件の間は実行ボタンを無効化する。OK 時は算出済みの [`RenamePlan`] を
//! そのまま返し、呼び出し側（`FileOperationController`）がジョブ投入と Undo 記録に使う。
//!
//! 検索モードは固定文字列/ワイルドカード/正規表現の 3 種（#936）。不正な正規表現は
//! プレビュー段階でサマリ欄にメッセージを出し、実行を抑止する。連番/桁揃え（#937）・
//! 大文字小文字変換（#938）は本ダイアログにルール行を足す形で拡張する。

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW,
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NM_CUSTOMDRAW, NMHDR, NMLVCUSTOMDRAW,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, EN_CHANGE, ES_AUTOHSCROLL,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_GROUP, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

use crate::application::batch_rename::{
    self, ConflictKind, EntryStatus, ExtensionScope, RenamePlan, ReplaceSpec, SearchMode,
    build_plan, build_replace_rule,
};
use crate::domain::FileSystem;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

const ID_SEARCH_LABEL: i32 = 101;
const ID_SEARCH_EDIT: i32 = 102;
const ID_REPLACE_LABEL: i32 = 103;
const ID_REPLACE_EDIT: i32 = 104;
const ID_EXT_CHECK: i32 = 105;
const ID_LISTVIEW: i32 = 106;
const ID_SUMMARY: i32 = 107;
const ID_MODE_LABEL: i32 = 108;
const ID_MODE_FIXED: i32 = 109;
const ID_MODE_WILDCARD: i32 = 110;
const ID_MODE_REGEX: i32 = 111;
const ID_CASE_CHECK: i32 = 112;

const ALL_CONTROL_IDS: [i32; 14] = [
    ID_SEARCH_LABEL,
    ID_SEARCH_EDIT,
    ID_REPLACE_LABEL,
    ID_REPLACE_EDIT,
    ID_MODE_LABEL,
    ID_MODE_FIXED,
    ID_MODE_WILDCARD,
    ID_MODE_REGEX,
    ID_EXT_CHECK,
    ID_CASE_CHECK,
    ID_LISTVIEW,
    ID_SUMMARY,
    id::ID_OK,
    id::ID_CANCEL,
];

/// `BS_AUTORADIOBUTTON`。`windows` クレートの `WindowsAndMessaging` に定数が無いため、
/// `panel_theme` と同じく Win32 の値を直接置く。
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;

const DIALOG_CLIENT_WIDTH: i32 = 560;
const MARGIN_H: i32 = 12;
const LABEL_W: i32 = 84;
const FIELD_X: i32 = MARGIN_H + LABEL_W + 8;
const FIELD_W: i32 = DIALOG_CLIENT_WIDTH - FIELD_X - MARGIN_H;
const ROW_H: i32 = 24;
const SEARCH_Y: i32 = 14;
const REPLACE_Y: i32 = SEARCH_Y + 32;
const MODE_Y: i32 = REPLACE_Y + 32;
const CHECK_Y: i32 = MODE_Y + 28;
const LIST_Y: i32 = CHECK_Y + 30;
/// 検索モードのラジオ 3 個の `(x オフセット, 幅)`。`FIELD_X` からの相対で、合計は
/// `FIELD_W`（444）を使い切る。
///
/// 幅はラベル文字列の実描画幅で決まるため、**日本語だけで見て詰めてはいけない**。
/// 当初 3 列目を 120 にしていたところ、英語の `Regular expression(&E)` が
/// `Regular express` で切れて記憶子ごと消えた。文言を短く保ちつつ、余りは
/// 全て列幅へ配っておく。
const MODE_RADIOS: [(i32, i32); 3] = [(0, 140), (144, 160), (308, 136)];
/// 拡張子スコープ / 大文字小文字のチェックボックス 2 個の `(x オフセット, 幅)`。
/// 同じ理由（英語の `Include file extension` が 172 では余裕が無い）で `FIELD_W` を使い切る。
const CHECK_COLUMNS: [(i32, i32); 2] = [(0, 190), (196, 248)];
const LIST_H: i32 = 220;
const LIST_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_H: i32 = 30;
const BUTTON_Y: i32 = SUMMARY_Y + 20 + 12;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;
const LIST_COL_WIDTHS: [i32; 3] = [190, 190, 136];

/// 衝突行の文字色（赤）。`COLORREF` は 0x00BBGGRR。
const CONFLICT_COLOR: COLORREF = COLORREF(0x0000_00C0);

/// エディットコントロールの現在のテキストを取得する。
fn edit_text(window: HWND, ctrl_id: i32) -> String {
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
            return String::new();
        };
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

/// 対象フォルダーを 1 度だけ列挙し、既存パスの集合（[`batch_rename::path_key`] 正規化）を作る。
///
/// 全項目が同一フォルダー配下でなければ `None`（この UI の対象は「カレントフォルダー内の選択
/// ファイル」なので通常は同一だが、そうでない入力を静かに誤判定しないため）。列挙に失敗した
/// 場合も `None` を返し、呼び出し側は `fs.exists` の逐次問い合わせへ落ちる。
///
/// 集合はダイアログを開いた時点のスナップショットで、表示中に外部でファイルが増減しても
/// 追随しない。プレビューの衝突表示が実態とずれ得るが、実行時の `rename` 自体は失敗として
/// 通常のエラー経路に乗るため、取り返しのつかない結果にはならない。
///
/// トレードオフ（判断の記録）: 入力のたびの「選択件数 × `exists`」を、開くとき 1 回の
/// 「フォルダー全列挙」へ移し替えている。巨大フォルダーで少数だけ選んだ場合はこの 1 回が
/// 逆に重くなるが、(1) そのフォルダーは直前に一覧表示で同等の列挙を済ませている、
/// (2) 重い側が 1 回きりで入力操作には乗らない、の 2 点から全列挙で一律に扱う。件数で
/// 経路を切り替える案は分岐が増えるわりに得が小さいため採らない。
fn collect_existing(
    fs: &Arc<dyn FileSystem>,
    items: &[(PathBuf, String)],
) -> Option<HashSet<String>> {
    let parent = items.first()?.0.parent()?.to_path_buf();
    if items
        .iter()
        .any(|(p, _)| p.parent() != Some(parent.as_path()))
    {
        return None;
    }
    let entries = crate::domain::file_system::collect_directory(fs.as_ref(), &parent).ok()?;
    Some(
        entries
            .iter()
            .map(|item| batch_rename::path_key(&item.path))
            .collect(),
    )
}

/// プランを実行してよいか。変更対象が 1 件以上あり、かつ衝突が 1 件も無いときだけ実行を許す。
///
/// 衝突を抱えたまま実行して一部だけ改名される状態を作らせないための、実行ボタンの有効条件
/// （#935 受け入れ条件）。
fn plan_can_execute(plan: &RenamePlan) -> bool {
    plan.has_applicable() && !plan.has_conflicts()
}

/// 実行ボタンの有効条件。[`plan_can_execute`] に加え、検索パターン自体が不正な間は
/// 実行させない（#936）。パターンが不正なときはプランを空にしているので実質は重複した
/// 判定だが、「不正なパターンでは実行しない」条件を状態から直接読めるようにしておく。
fn can_execute_state(pattern_error: Option<&String>, plan: &RenamePlan) -> bool {
    pattern_error.is_none() && plan_can_execute(plan)
}

/// チェックボックス/ラジオが選択状態か。オートチェックボックスは通知が届いた時点で
/// 状態が反転済みなので、内部フラグを反転させるのではなくコントロールの実状態を読む
/// （通知が重複しても結果がずれない）。
fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .map(|c| SendMessageW(c, BM_GETCHECK, None, None).0 as usize == BST_CHECKED)
            .unwrap_or(false)
    }
}

/// 検索モードに対応するラジオボタンのコントロール ID。
fn mode_ctrl_id(mode: SearchMode) -> i32 {
    match mode {
        SearchMode::Fixed => ID_MODE_FIXED,
        SearchMode::Wildcard => ID_MODE_WILDCARD,
        SearchMode::Regex => ID_MODE_REGEX,
    }
}

/// ラジオボタンのコントロール ID に対応する検索モード。モード以外の ID なら `None`。
fn mode_from_ctrl_id(ctrl_id: i32) -> Option<SearchMode> {
    match ctrl_id {
        ID_MODE_FIXED => Some(SearchMode::Fixed),
        ID_MODE_WILDCARD => Some(SearchMode::Wildcard),
        ID_MODE_REGEX => Some(SearchMode::Regex),
        _ => None,
    }
}

/// プラン 1 項目の状態を表示文字列にする。
fn status_text(status: &EntryStatus) -> String {
    match status {
        EntryStatus::Ok => crate::fl!("batch-rename-status-ok"),
        EntryStatus::Unchanged => crate::fl!("batch-rename-status-unchanged"),
        EntryStatus::Conflict(ConflictKind::DuplicateInBatch) => {
            crate::fl!("batch-rename-status-duplicate")
        }
        EntryStatus::Conflict(ConflictKind::ExistsOnDisk) => {
            crate::fl!("batch-rename-status-exists")
        }
        EntryStatus::Conflict(ConflictKind::Invalid) => crate::fl!("batch-rename-status-invalid"),
    }
}

struct DialogState {
    /// リネーム対象の `(パス, 表示名)`。呼び出し側の選択順を保つ。
    items: Vec<(PathBuf, String)>,
    /// 既存ファイル衝突の判定に使う FS。[`existing`](Self::existing) を作れなかったときの
    /// フォールバック（1 件ずつ `exists` を問い合わせる）に使う。
    fs: Arc<dyn FileSystem>,
    /// 対象フォルダーの既存パス集合（[`batch_rename::path_key`] 正規化済み）。
    ///
    /// 既存ファイル衝突の判定を**ダイアログを開いた時点の 1 回の列挙**で賄うためのキャッシュ。
    /// 入力 1 文字ごとに選択件数ぶんの `fs.exists` を UI スレッドで叩くと、大量選択や
    /// ネットワーク FS（`sftp://` / `ftp://` / クラウド）で入力が固まるため事前に読む。
    /// 列挙できなかった場合（対象が複数フォルダーにまたがる・列挙失敗）は `None` とし、
    /// 従来どおり `fs.exists` へ落とす。
    existing: Option<HashSet<String>>,
    search: String,
    replace: String,
    /// 検索文字列の解釈方法（#936）。
    mode: SearchMode,
    /// 大文字小文字を区別しない（全モードに効く）。
    ignore_case: bool,
    scope: ExtensionScope,
    /// パターンが不正でルールを構築できなかったときの表示用メッセージ（#936）。
    /// `Some` の間はプランを空にし、サマリ欄へ理由を出して実行を抑止する。
    pattern_error: Option<String>,
    /// 直近に算出したプラン。プレビュー表示と OK 時の戻り値を兼ねる。
    plan: RenamePlan,
    /// OK で確定したプラン。キャンセル時は `None` のまま。
    result: Option<RenamePlan>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        let label = |text: &str, y: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(MARGIN_H, y + 4, LABEL_W, 20)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        let edit_style = WINDOW_STYLE(
            WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        );

        label(
            &crate::fl!("batch-rename-search-label"),
            SEARCH_Y,
            ID_SEARCH_LABEL,
        )?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .text(&self.search)
            .style(edit_style)
            .rect(FIELD_X, SEARCH_Y, FIELD_W, ROW_H)
            .id(ID_SEARCH_EDIT)
            .build()?;

        label(
            &crate::fl!("batch-rename-replace-label"),
            REPLACE_Y,
            ID_REPLACE_LABEL,
        )?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .text(&self.replace)
            .style(edit_style)
            .rect(FIELD_X, REPLACE_Y, FIELD_W, ROW_H)
            .id(ID_REPLACE_EDIT)
            .build()?;

        label(
            &crate::fl!("batch-rename-mode-label"),
            MODE_Y,
            ID_MODE_LABEL,
        )?;
        let modes = [
            (ID_MODE_FIXED, crate::fl!("batch-rename-mode-fixed")),
            (ID_MODE_WILDCARD, crate::fl!("batch-rename-mode-wildcard")),
            (ID_MODE_REGEX, crate::fl!("batch-rename-mode-regex")),
        ];
        for (i, (ctrl_id, text)) in modes.iter().enumerate() {
            let (dx, width) = MODE_RADIOS[i];
            // 先頭だけ WS_GROUP でラジオグループを開始する（以降の 2 個が同じグループに
            // 入り、相互排他になる）。
            let mut style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON);
            if i == 0 {
                style |= WS_GROUP | WS_TABSTOP;
            }
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(style)
                .rect(FIELD_X + dx, MODE_Y + 2, width, 20)
                .id(*ctrl_id)
                .build()?;
        }

        // 拡張子チェックにも WS_GROUP を付け、直前のラジオグループをここで終端する。
        // 付けないと自動ラジオの相互排他がこのチェックボックスまで及び、ラジオを選ぶたびに
        // チェックが外れてしまう。
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-include-extension"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_GROUP.0 | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
            ))
            .rect(
                FIELD_X + CHECK_COLUMNS[0].0,
                CHECK_Y,
                CHECK_COLUMNS[0].1,
                20,
            )
            .id(ID_EXT_CHECK)
            .build()?;

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-ignore-case"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
            ))
            .rect(
                FIELD_X + CHECK_COLUMNS[1].0,
                CHECK_Y,
                CHECK_COLUMNS[1].1,
                20,
            )
            .id(ID_CASE_CHECK)
            .build()?;

        // 初期モード（固定文字列）を選択状態にする。
        unsafe {
            if let Ok(radio) = GetDlgItem(Some(window), mode_ctrl_id(self.mode)) {
                SendMessageW(radio, BM_SETCHECK, Some(WPARAM(BST_CHECKED)), None);
            }
        }

        let lv_style =
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_TABSTOP.0 | LVS_REPORT);
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(lv_style.0 | LVS_SHOWSELALWAYS))
            .rect(MARGIN_H, LIST_Y, LIST_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;

        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("batch-rename-col-old"),
                    crate::fl!("batch-rename-col-new"),
                    crate::fl!("batch-rename-col-status"),
                ];
                for (i, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        cx: s(LIST_COL_WIDTHS[i], dpi),
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(i)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, SUMMARY_Y, LIST_W, 20)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-execute"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
            ))
            .rect_raw(btn_xs[0], btn_y, s(96, dpi), s(BUTTON_H, dpi))
            .id(id::ID_OK)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-cancel"))
            .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP)
            .rect_raw(btn_xs[1], btn_y, s(96, dpi), s(BUTTON_H, dpi))
            .id(id::ID_CANCEL)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// 現在の入力からプランを算出し直す。
    ///
    /// 既存ファイル衝突の判定は、可能なら事前列挙した [`existing`](Self::existing) の集合引きで
    /// 済ませ、I/O を伴わないようにする（入力のたびに走るため）。集合を作れなかったときのみ
    /// `fs.exists` へ落とす。
    ///
    /// パターンが不正（正規表現モードで構文エラー）なら、プランを空にして
    /// [`pattern_error`](Self::pattern_error) を立てる。入力途中は不正な状態を通るのが普通なので
    /// ダイアログは出さず、サマリ欄の表示と実行ボタンの無効化だけで知らせる（#936）。
    fn recompute(&mut self) {
        let spec = ReplaceSpec {
            mode: self.mode,
            search: self.search.clone(),
            replace: self.replace.clone(),
            case_insensitive: self.ignore_case,
        };
        let rule = match build_replace_rule(&spec) {
            Ok(rule) => {
                self.pattern_error = None;
                rule
            }
            Err(err) => {
                self.pattern_error = Some(err.message);
                self.plan = RenamePlan::default();
                return;
            }
        };
        let plan = match &self.existing {
            Some(set) => build_plan(&self.items, rule.as_ref(), self.scope, |p| {
                set.contains(&batch_rename::path_key(p))
            }),
            None => {
                let fs = &self.fs;
                build_plan(&self.items, rule.as_ref(), self.scope, |p| fs.exists(p))
            }
        };
        self.plan = plan;
    }

    fn refresh_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
            for (row, entry) in self.plan.entries.iter().enumerate() {
                let cols = [
                    entry.old_name.clone(),
                    entry.new_name.clone(),
                    status_text(&entry.status),
                ];
                for (col_idx, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row as i32,
                        iSubItem: col_idx as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let msg = if col_idx == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
    }

    /// 件数サマリ（パターンが不正ならその理由）を更新し、実行ボタンの有効/無効を決める。
    ///
    /// 実行できるのは「パターンが正しく、変更対象が 1 件以上あり、かつ衝突が 1 件も無い」
    /// ときだけ。衝突を抱えたまま実行して一部だけ改名される状態を作らせない（#935 受け入れ条件）。
    fn refresh_summary(&self, window: HWND) {
        let summary = match &self.pattern_error {
            Some(detail) => crate::fl!("batch-rename-invalid-pattern", detail = detail.as_str()),
            None => {
                let changed = self.plan.applicable().count();
                let conflicts = self
                    .plan
                    .entries
                    .iter()
                    .filter(|e| matches!(e.status, EntryStatus::Conflict(_)))
                    .count();
                crate::fl!(
                    "batch-rename-summary",
                    changed = changed,
                    conflicts = conflicts
                )
            }
        };
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_SUMMARY) {
                let wide: Vec<u16> = summary
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect::<Vec<u16>>();
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
            }
            if let Ok(btn) = GetDlgItem(Some(window), id::ID_OK) {
                let _ = EnableWindow(btn, self.can_execute());
            }
        }
    }

    /// 実行可能か（パターンが正しく、変更対象があり衝突が無い）。
    fn can_execute(&self) -> bool {
        can_execute_state(self.pattern_error.as_ref(), &self.plan)
    }

    fn refresh_preview(&mut self, window: HWND) {
        self.recompute();
        self.refresh_list(window);
        self.refresh_summary(window);
    }

    /// ListView の行描画で、衝突行の文字色を赤にする（NM_CUSTOMDRAW）。
    fn on_custom_draw(&self, lparam: LPARAM) -> LRESULT {
        let cd = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
        match cd.nmcd.dwDrawStage {
            CDDS_PREPAINT => LRESULT(CDRF_NOTIFYITEMDRAW as isize),
            CDDS_ITEMPREPAINT => {
                let row = cd.nmcd.dwItemSpec;
                if let Some(entry) = self.plan.entries.get(row)
                    && matches!(entry.status, EntryStatus::Conflict(_))
                {
                    cd.clrText = CONFLICT_COLOR;
                    return LRESULT(CDRF_NEWFONT as isize);
                }
                LRESULT(CDRF_DODEFAULT as isize)
            }
            _ => LRESULT(CDRF_DODEFAULT as isize),
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("BatchRenameDialog: failed to create controls: {}", e);
            return LRESULT(-1);
        }
        self.refresh_preview(window);
        unsafe {
            if let Ok(edit) = GetDlgItem(Some(window), ID_SEARCH_EDIT) {
                let _ = SetFocus(Some(edit));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id_val: i32) -> LRESULT {
        if let Some(mode) = mode_from_ctrl_id(id_val) {
            // オートラジオは通知前に選択が移っている。同じモードの再クリックでも
            // 再計算するだけで結果は変わらない。
            self.mode = mode;
            self.refresh_preview(window);
            return LRESULT(0);
        }
        match id_val {
            ID_EXT_CHECK => {
                self.scope = if is_checked(window, ID_EXT_CHECK) {
                    ExtensionScope::FullName
                } else {
                    ExtensionScope::Stem
                };
                self.refresh_preview(window);
            }
            ID_CASE_CHECK => {
                self.ignore_case = is_checked(window, ID_CASE_CHECK);
                self.refresh_preview(window);
            }
            id::ID_OK => {
                // Enter キーは既定ボタンが無効でも WM_COMMAND(IDOK) を届けうるため、
                // 実行可否をここで必ず再確認する。
                if self.can_execute() {
                    self.result = Some(self.plan.clone());
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            id::ID_CANCEL => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        // 入力のたびにプランを再計算してプレビューを更新する。`dialog_wnd_proc` の
        // `on_command` は通知コードを落として id だけを渡すため、EN_CHANGE はここで拾う。
        if message == WM_COMMAND {
            let ctrl_id = (wparam.0 & 0xFFFF) as i32;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if notify == EN_CHANGE && (ctrl_id == ID_SEARCH_EDIT || ctrl_id == ID_REPLACE_EDIT) {
                if ctrl_id == ID_SEARCH_EDIT {
                    self.search = edit_text(window, ID_SEARCH_EDIT);
                } else {
                    self.replace = edit_text(window, ID_REPLACE_EDIT);
                }
                self.refresh_preview(window);
                return Some(LRESULT(0));
            }
            return None;
        }
        if message == WM_NOTIFY {
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            if hdr.idFrom == ID_LISTVIEW as usize && hdr.code == NM_CUSTOMDRAW {
                return Some(self.on_custom_draw(lparam));
            }
            return None;
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_Y - 12, self.dpi))
    }
}

pub struct BatchRenameDialog;

impl BatchRenameDialog {
    /// 一括リネームダイアログをモーダルで表示し、実行が選ばれたらそのプランを返す。
    ///
    /// `items` は `(パス, 表示名)` の列で、`FileOperationController::get_selected_items` の
    /// 戻り値をそのまま渡せる。`fs` は既存ファイル衝突の判定に使う。
    pub fn show(
        parent: HWND,
        items: Vec<(PathBuf, String)>,
        fs: Arc<dyn FileSystem>,
        h_font: HFONT,
    ) -> Option<RenamePlan> {
        if items.is_empty() {
            return None;
        }
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // 既存衝突判定用のスナップショットは、ウィンドウを作る前に 1 度だけ取る。
        let existing = collect_existing(&fs, &items);
        let state = Rc::new(RefCell::new(DialogState {
            items,
            fs,
            existing,
            search: String::new(),
            replace: String::new(),
            mode: SearchMode::Fixed,
            ignore_case: false,
            scope: ExtensionScope::Stem,
            pattern_error: None,
            plan: RenamePlan::default(),
            result: None,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);
        let title = crate::fl!("batch-rename-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerBatchRenameDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                // モーダルループを抜けた後に `Rc` を回収し、確定したプランを取り出す。
                // 借用ガードを内側ブロックに閉じ込め、`state` の破棄より先に解放する。
                let state = unsafe { Rc::from_raw(state_ptr) };
                {
                    let mut st = state.borrow_mut();
                    st.result.take()
                }
            }
            Err(e) => {
                log::error!("BatchRenameDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::batch_rename::RenamePlanEntry;

    fn entry(status: EntryStatus) -> RenamePlanEntry {
        RenamePlanEntry {
            old_path: PathBuf::from("C:\\d\\a.txt"),
            old_name: "a.txt".to_string(),
            new_name: "b.txt".to_string(),
            new_path: PathBuf::from("C:\\d\\b.txt"),
            status,
        }
    }

    /// 状態表示は全バリアントを網羅し、未対応で空文字になる列を作らない。
    #[test]
    fn status_text_covers_all_variants() {
        let variants = [
            EntryStatus::Ok,
            EntryStatus::Unchanged,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch),
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk),
            EntryStatus::Conflict(ConflictKind::Invalid),
        ];
        for v in variants {
            assert!(!status_text(&v).is_empty(), "{v:?} の表示文字列が空");
        }
    }

    /// 実行可否: 変更対象があり衝突が無いときだけ true。
    #[test]
    fn can_execute_requires_applicable_and_no_conflict() {
        let make = |entries: Vec<RenamePlanEntry>| RenamePlan { entries };

        // 変更対象あり・衝突なし → 実行可。
        assert!(plan_can_execute(&make(vec![entry(EntryStatus::Ok)])));

        // 変更対象なし（全件 Unchanged）→ 実行不可。
        assert!(!plan_can_execute(&make(vec![entry(
            EntryStatus::Unchanged
        )])));

        // 衝突が 1 件でもあれば、他に変更対象があっても実行不可。
        assert!(!plan_can_execute(&make(vec![
            entry(EntryStatus::Ok),
            entry(EntryStatus::Conflict(ConflictKind::DuplicateInBatch)),
        ])));

        // 空プラン → 実行不可。
        assert!(!plan_can_execute(&make(vec![])));
    }

    /// パターンが不正な間は、たとえプラン側が実行可能に見えても実行させない（#936）。
    #[test]
    fn can_execute_is_blocked_while_pattern_is_invalid() {
        let plan = RenamePlan {
            entries: vec![entry(EntryStatus::Ok)],
        };
        assert!(can_execute_state(None, &plan));

        let err = "unclosed group".to_string();
        assert!(!can_execute_state(Some(&err), &plan));
    }

    /// 検索モードとラジオのコントロール ID が 1 対 1 に対応し、往復して元へ戻る。
    /// 対応が崩れるとモードを切り替えてもプレビューが変わらない（無言の不一致）。
    #[test]
    fn mode_ctrl_id_round_trips() {
        for mode in [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex] {
            assert_eq!(mode_from_ctrl_id(mode_ctrl_id(mode)), Some(mode));
        }
        // モード以外のコントロールをモード切替と取り違えない。
        for other in [ID_SEARCH_EDIT, ID_EXT_CHECK, ID_CASE_CHECK, id::ID_OK] {
            assert_eq!(mode_from_ctrl_id(other), None);
        }
    }

    /// 追加した行（モード・チェック）の**スロット配置**が、ダイアログ幅に収まり互いに
    /// 重ならないこと。
    ///
    /// 検証しているのは座標と幅だけで、**ラベル文字列がスロット幅に収まるかは見ていない**
    /// （実描画幅の測定に `HFONT` と DC が要り、ロケールごとに変わるため）。文言を追加・
    /// 変更したときは日本語と英語の両方で実機表示を確認すること。実際、当初この検証を
    /// 通過した状態で英語の `Regular expression(&E)` が切れていた。
    #[test]
    fn added_rows_fit_within_dialog_width() {
        for (dx, width) in MODE_RADIOS.iter().chain(CHECK_COLUMNS.iter()) {
            assert!(
                FIELD_X + dx + width <= DIALOG_CLIENT_WIDTH - MARGIN_H,
                "({dx}, {width}) がダイアログ幅を超える"
            );
        }
        // 列同士が重ならないこと。
        for pair in [MODE_RADIOS.as_slice(), CHECK_COLUMNS.as_slice()] {
            for w in pair.windows(2) {
                assert!(
                    w[0].0 + w[0].1 <= w[1].0,
                    "{:?} と {:?} が重なる",
                    w[0],
                    w[1]
                );
            }
        }
    }
}
