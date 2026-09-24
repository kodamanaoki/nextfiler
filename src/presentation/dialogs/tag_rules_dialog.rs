//! タグの自動付与ルールの編集ダイアログ（#1455）。
//!
//! 一覧（評価順）と、右側の編集欄——配るタグ・条件・場所・有効——の組。作法は
//! [`tag_manage_dialog`](super::tag_manage_dialog) と同じで、メモリ上の
//! [`TagManager`] を書き換えて「変更したか」を返し、保存（`tags.toml`）は呼び出し側
//! （`TagController`）が閉じた後にまとめて行う。
//!
//! # 条件はここで検算してから入れる
//!
//! 打った条件はそのまま持たず、[`parse_condition`] を通してから
//! [`TagRule`] にする。効かないものを黙って抱えないための関門が 2 つある:
//!
//! - **評価に I/O や走査が要るトークン**（`content:` / `empty:` / `tag:`）は落ちる。落ちた
//!   ことを警告で伝えてから続ける——黙って消すと「書いたのに効かない」になり、拒むと
//!   検索からコピーした条件が丸ごと通らなくなる。
//! - **条件も場所も無いルールは拒む。** それは全項目に一致する指定で、押した瞬間に一覧が
//!   一色になる。打ちかけを保存しただけでそうなるのは事故にしか見えない。
//!
//! # タグが 0 件なら作れない
//!
//! ルールは配る先のタグが要る。タグが 1 つも無いときは編集欄を出さず、先にタグを作るよう
//! 促す（空のコンボボックスを置いて「追加」だけ押せる形にすると、押しても何も起きない）。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL,
    CBS_DROPDOWNLIST, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, LBN_SELCHANGE, MB_ICONWARNING,
    MB_OK, MB_OKCANCEL, MESSAGEBOX_RESULT, MessageBoxW, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_KEYDOWN, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, w};

use crate::application::tag_manager::TagManager;
use crate::application::tag_rule::{TagRule, parse_condition};
use crate::domain::tag::{Tag, TagId, TagStore};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// チェックボックスの状態値。`windows` クレートの `WindowsAndMessaging` に定数が無いため、
/// `batch_rename_dialog` と同じく Win32 の値を直接置く。
const BST_CHECKED: usize = 1;

const ID_LISTBOX: i32 = 101;
const ID_LABEL_TAG: i32 = 102;
const ID_COMBO_TAG: i32 = 103;
const ID_LABEL_CONDITION: i32 = 104;
const ID_EDIT_CONDITION: i32 = 105;
const ID_LABEL_UNDER: i32 = 106;
const ID_EDIT_UNDER: i32 = 107;
const ID_CHECK_ENABLED: i32 = 108;
const ID_LABEL_HINT: i32 = 109;
const ID_BTN_ADD: i32 = 110;
const ID_BTN_UPDATE: i32 = 111;
const ID_BTN_DELETE: i32 = 112;
const ID_BTN_CLOSE: i32 = 113;

const ALL_CONTROL_IDS: &[i32] = &[
    ID_LISTBOX,
    ID_LABEL_TAG,
    ID_COMBO_TAG,
    ID_LABEL_CONDITION,
    ID_EDIT_CONDITION,
    ID_LABEL_UNDER,
    ID_EDIT_UNDER,
    ID_CHECK_ENABLED,
    ID_LABEL_HINT,
    ID_BTN_ADD,
    ID_BTN_UPDATE,
    ID_BTN_DELETE,
    ID_BTN_CLOSE,
];

// レイアウト定数（96 DPI 基準）
const MARGIN: i32 = 12;
const LIST_X: i32 = MARGIN;
const LIST_Y: i32 = MARGIN;
const LIST_W: i32 = 300;
const LIST_H: i32 = 312;
const FIELD_X: i32 = LIST_X + LIST_W + MARGIN; // 324
const FIELD_W: i32 = 240;
const LABEL_H: i32 = 18;
const EDIT_H: i32 = 24;
const TAG_LABEL_Y: i32 = LIST_Y; // 12
const TAG_COMBO_Y: i32 = TAG_LABEL_Y + LABEL_H + 2; // 32
/// ドロップダウンを開いたときの高さも含めた指定（COMBOBOX の作成規約）。
const TAG_COMBO_DROPPED_H: i32 = 200;
const CONDITION_LABEL_Y: i32 = TAG_COMBO_Y + EDIT_H + 8; // 64
const CONDITION_EDIT_Y: i32 = CONDITION_LABEL_Y + LABEL_H + 2; // 84
const UNDER_LABEL_Y: i32 = CONDITION_EDIT_Y + EDIT_H + 8; // 116
const UNDER_EDIT_Y: i32 = UNDER_LABEL_Y + LABEL_H + 2; // 136
const CHECK_Y: i32 = UNDER_EDIT_Y + EDIT_H + 8; // 168
const CHECK_H: i32 = 20;
/// 使えるトークンの案内。**5 行ぶんの高さを取る。**
///
/// `STATIC` は `SS_LEFT` で折り返す（#967）が `SS_ENDELLIPSIS` を持たないので、足りない
/// 行は省略記号も出さずに**黙って消える**（#1384 と同じ罠）。実機で数えると
/// [`FIELD_W`] = 240 論理 px に載るのは**全角およそ 18 文字**で、この文面は 3 行前後になる。
/// 2 行ぶんしか確保していなかったときは、後半の「`content:` / `empty:` / `tag:` は不可」が
/// 丸ごと画面から消えていた——ダイアログが事前に伝えるべき制約が、そこだけ読めない状態
/// だった。行数を見積もる代わりに**倍の余白を積む**のが、字幅の見積もりを外しても
/// 文が消えない唯一の形である（ラベル側は逆に、1 行に収まる短さへ文面を詰めた）。
const HINT_Y: i32 = CHECK_Y + CHECK_H + 8; // 196
const HINT_H: i32 = LABEL_H * 5;
const SMALL_BTN_GAP: i32 = 4;
const SMALL_BTN_W: i32 = (FIELD_W - SMALL_BTN_GAP * 2) / 3; // 77
const SMALL_BTN_H: i32 = 28;
const SMALL_BTN_Y: i32 = HINT_Y + HINT_H + 8; // 294
const DIALOG_CLIENT_W: i32 = FIELD_X + FIELD_W + MARGIN; // 576
const BUTTON_AREA_TOP: i32 = LIST_Y + LIST_H + MARGIN; // 336
const BTN_W: i32 = 96;
const BTN_H: i32 = 30;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + MARGIN; // 348
const BTN_CLOSE_X: i32 = DIALOG_CLIENT_W - MARGIN - BTN_W; // 468
const DIALOG_CLIENT_H: i32 = BUTTON_Y + BTN_H + MARGIN; // 390

/// 右の編集欄がボタン帯より下へはみ出していないこと。レイアウト定数を 1 つ動かすと
/// 静かに崩れる関係なので、定数側で縛っておく。
const _: () = assert!(SMALL_BTN_Y + SMALL_BTN_H <= LIST_Y + LIST_H);

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

/// 自動付与ルールの編集ダイアログを開く。戻り値は「ルールを変更したか」（呼び出し側が
/// 保存の要否に使う）。
pub fn show(parent: HWND, store: &Arc<TagManager>, h_font: HFONT) -> bool {
    let dpi = unsafe {
        let d = GetDpiForWindow(parent);
        if d == 0 { 96 } else { d }
    };

    let state = Rc::new(RefCell::new(DialogState {
        changed: false,
        rules: store.rules(),
        tags: store.tags(),
        store: store.clone(),
        h_font,
        dpi,
    }));
    let state_ptr = Rc::into_raw(state.clone());

    let title = crate::fl!("dialog-tag-rules-title");
    let handle = DialogHelper::register_and_create_window(
        crate::presentation::dialogs::dialog_helper::WindowCreateParams {
            parent,
            class_name: w!("NextFilerTagRulesDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_W, dpi),
            height: s(DIALOG_CLIENT_H, dpi),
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
            return false;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);

    // `Rc::from_raw` で所有権を取り戻してから読む（取り戻さないと生成側の 1 個が漏れる）。
    let state = unsafe { Rc::from_raw(state_ptr) };
    state.borrow().changed
}

struct DialogState {
    changed: bool,
    /// 編集中のルール。**閉じるまでストアへ書かない**のではなく、変更のたびに
    /// [`TagManager::set_rules`] で反映する——前処理を組み直す口がそこにしかなく、
    /// 二重に持つと「一覧には出ているのに効かない」状態が生まれる。ここに持つのは
    /// 一覧の描画と編集欄の読み書きのため。
    rules: Vec<TagRule>,
    /// タグ定義（コンボボックスの並び順）。ダイアログを開いているあいだは変わらない。
    tags: Vec<Tag>,
    store: Arc<TagManager>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    unsafe fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        ControlBuilder::new(window, dpi)
            .class(w!("LISTBOX"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
            .rect(LIST_X, LIST_Y, LIST_W, LIST_H)
            .id(ID_LISTBOX)
            .build()?;

        let label = |text: &str, y: i32, h: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("STATIC"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(FIELD_X, y, FIELD_W, h)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        let edit = |y: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                // 条件も場所も 1 行に収まらないことが多い。横スクロールを付けないと、
                // 入力キャレットが右端で止まって続きが打てない（#985）。
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
                .rect(FIELD_X, y, FIELD_W, EDIT_H)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };

        label(
            &crate::fl!("dialog-tag-rules-label-tag"),
            TAG_LABEL_Y,
            LABEL_H,
            ID_LABEL_TAG,
        )?;
        let combo = ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32))
            .rect(FIELD_X, TAG_COMBO_Y, FIELD_W, TAG_COMBO_DROPPED_H)
            .id(ID_COMBO_TAG)
            .build()?;
        for tag in &self.tags {
            add_string(
                combo,
                CB_ADDSTRING,
                &crate::infrastructure::tag_aggregate_filesystem::tag_label(tag),
            );
        }
        if !self.tags.is_empty() {
            unsafe {
                let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(0)), None);
            }
        }

        label(
            &crate::fl!("dialog-tag-rules-label-condition"),
            CONDITION_LABEL_Y,
            LABEL_H,
            ID_LABEL_CONDITION,
        )?;
        edit(CONDITION_EDIT_Y, ID_EDIT_CONDITION)?;
        label(
            &crate::fl!("dialog-tag-rules-label-under"),
            UNDER_LABEL_Y,
            LABEL_H,
            ID_LABEL_UNDER,
        )?;
        edit(UNDER_EDIT_Y, ID_EDIT_UNDER)?;

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-tag-rules-check-enabled"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX as u32,
            ))
            .rect(FIELD_X, CHECK_Y, FIELD_W, CHECK_H)
            .id(ID_CHECK_ENABLED)
            .build()?;
        set_checked(window, ID_CHECK_ENABLED, true);

        label(
            &crate::fl!("dialog-tag-rules-hint"),
            HINT_Y,
            HINT_H,
            ID_LABEL_HINT,
        )?;

        for (index, (ctrl_id, label_key, x)) in [
            (ID_BTN_ADD, "dialog-tag-rules-btn-add", FIELD_X),
            (
                ID_BTN_UPDATE,
                "dialog-tag-rules-btn-update",
                FIELD_X + SMALL_BTN_W + SMALL_BTN_GAP,
            ),
            (
                ID_BTN_DELETE,
                "dialog-tag-rules-btn-delete",
                FIELD_X + (SMALL_BTN_W + SMALL_BTN_GAP) * 2,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&crate::infrastructure::i18n::tr(label_key))
                .style(WS_CHILD | WS_VISIBLE)
                .rect(x, SMALL_BTN_Y, SMALL_BTN_W, SMALL_BTN_H)
                .id(ctrl_id);
            // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-tag-rules-btn-close"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(BTN_CLOSE_X, BUTTON_Y, BTN_W, BTN_H)
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// 一覧を今のルールで組み直し、`select` の位置を選び直す。
    fn populate(&self, window: HWND, select: Option<usize>) {
        let Ok(listbox) = (unsafe { GetDlgItem(Some(window), ID_LISTBOX) }) else {
            return;
        };
        unsafe {
            let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
        }
        for rule in &self.rules {
            add_string(listbox, LB_ADDSTRING, &self.rule_label(rule));
        }
        // 削除で末尾が消えた場合は 1 つ手前へ寄せる。範囲外を渡すと選択なしになり、
        // 続けて「更新」を押しても何も起きない理由が画面から読めない。
        let index = select.map(|i| i.min(self.rules.len().saturating_sub(1)));
        if let Some(index) = index
            && !self.rules.is_empty()
        {
            unsafe {
                let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(index)), None);
            }
            self.load_fields(window, index);
        }
    }

    /// 一覧の 1 行。「どのタグが・何に付くか」が読める順に並べる。
    ///
    /// 無効なルールには印を添える。付けないと、条件だけ見て「効いているのに一致しない」と
    /// 誤読する（チェックボックスは選択中の 1 件しか映さない）。
    fn rule_label(&self, rule: &TagRule) -> String {
        let name = self
            .tags
            .iter()
            .find(|t| t.id == rule.tag)
            .map(crate::infrastructure::tag_aggregate_filesystem::tag_label)
            .unwrap_or_default();
        let mut condition = rule.condition_text();
        if let Some(under) = &rule.under {
            if !condition.is_empty() {
                condition.push(' ');
            }
            condition.push_str(&crate::fl!("dialog-tag-rules-under-suffix", under = under));
        }
        let line = crate::fl!(
            "dialog-tag-rules-list-item",
            tag = name,
            condition = condition
        );
        if rule.enabled {
            line
        } else {
            crate::fl!("dialog-tag-rules-list-item-disabled", rule = line)
        }
    }

    /// 選択中のルールを右側の入力欄へ写す。
    fn load_fields(&self, window: HWND, index: usize) {
        let Some(rule) = self.rules.get(index) else {
            return;
        };
        if let Some(pos) = self.tags.iter().position(|t| t.id == rule.tag)
            && let Ok(combo) = unsafe { GetDlgItem(Some(window), ID_COMBO_TAG) }
        {
            unsafe {
                let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(pos)), None);
            }
        }
        set_text(window, ID_EDIT_CONDITION, &rule.condition_text());
        set_text(
            window,
            ID_EDIT_UNDER,
            rule.under.as_deref().unwrap_or_default(),
        );
        set_checked(window, ID_CHECK_ENABLED, rule.enabled);
    }

    fn selected_index(window: HWND) -> Option<usize> {
        let listbox = unsafe { GetDlgItem(Some(window), ID_LISTBOX) }.ok()?;
        let idx = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
        (idx >= 0).then_some(idx as usize)
    }

    fn selected_tag(&self, window: HWND) -> Option<TagId> {
        let combo = unsafe { GetDlgItem(Some(window), ID_COMBO_TAG) }.ok()?;
        let idx = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None).0 };
        let idx = usize::try_from(idx).ok()?;
        self.tags.get(idx).map(|t| t.id.clone())
    }

    /// 入力欄からルールを 1 件組む。組めない・組んでも効かないときは理由を出して `None`。
    ///
    /// 「追加」と「更新」の両方がここを通る。検算を 2 か所に書くと、片方だけ通る抜け道が
    /// できる。
    fn rule_from_fields(&self, window: HWND) -> Option<TagRule> {
        let Some(tag) = self.selected_tag(window) else {
            // タグが 1 つも無い（コンボが空）。先に作ってもらう。
            warn(window, &crate::fl!("dialog-tag-rules-need-a-tag"));
            return None;
        };
        let condition = text_of(window, ID_EDIT_CONDITION);
        let under = text_of(window, ID_EDIT_UNDER);

        let parsed = parse_condition(&condition);
        if !parsed.dropped.is_empty()
            && !confirm(
                window,
                &crate::fl!(
                    "dialog-tag-rules-dropped-tokens",
                    tokens = parsed
                        .dropped
                        .iter()
                        .map(|k| format!("{k}:"))
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
            )
        {
            return None;
        }

        let rule = TagRule::new(
            tag,
            &condition,
            &under,
            is_checked(window, ID_CHECK_ENABLED),
        );
        if rule.is_unbounded() {
            // 条件も場所も無いルールは全項目に一致する。保存させると一覧が一色になる。
            warn(window, &crate::fl!("dialog-tag-rules-needs-a-condition"));
            return None;
        }
        Some(rule)
    }

    /// 編集結果をストアへ反映し、一覧を組み直す。
    ///
    /// **ストアへ渡すのが唯一の反映口**（[`TagManager::set_rules`]）。ここを通さずに
    /// `self.rules` だけ書き換えると、前処理済みのルールが組み直されず、一覧には出ている
    /// のに行に効かない状態になる。
    fn commit(&mut self, window: HWND, select: Option<usize>) {
        self.store.set_rules(self.rules.clone());
        // 定義に無いタグを指すルールは `set_rules` が落とすので、引き直して揃える。
        self.rules = self.store.rules();
        self.changed = true;
        self.populate(window, select);
    }
}

impl DialogHandler for DialogState {
    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = unsafe { self.create_controls(window) } {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        self.populate(window, Some(0));
        if let Ok(listbox) = unsafe { GetDlgItem(Some(window), ID_LISTBOX) } {
            unsafe {
                let _ = SetFocus(Some(listbox));
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_KEYDOWN && wparam.0 == VK_ESCAPE.0 as usize {
            DialogHelper::restore_parent_and_close(window);
            return Some(LRESULT(0));
        }
        None
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_LISTBOX => {
                // 拾うのは選択変更だけ。絞らないと `LBN_KILLFOCUS` でも欄が書き戻り、
                // 入力欄へ値を流し込んでから「追加」を押しても選択中ルールの値が
                // 登録される（#1946）。
                if code == LBN_SELCHANGE
                    && let Some(index) = Self::selected_index(window)
                {
                    self.load_fields(window, index);
                }
            }
            ID_BTN_ADD => {
                if let Some(rule) = self.rule_from_fields(window) {
                    self.rules.push(rule);
                    let last = self.rules.len().saturating_sub(1);
                    self.commit(window, Some(last));
                }
            }
            ID_BTN_UPDATE => {
                if let Some(index) = Self::selected_index(window)
                    && index < self.rules.len()
                    && let Some(rule) = self.rule_from_fields(window)
                {
                    self.rules[index] = rule;
                    self.commit(window, Some(index));
                }
            }
            ID_BTN_DELETE => {
                // 削除は確認を挟まない。ルールは付与そのものではないので、消しても
                // 手で付けたタグは 1 つも失われない（タグ削除が確認を挟むのとはここが違う）。
                if let Some(index) = Self::selected_index(window)
                    && index < self.rules.len()
                {
                    self.rules.remove(index);
                    self.commit(window, Some(index));
                }
            }
            // 2 = IDCANCEL（`IsDialogMessageW` が VK_ESCAPE を変換して送ってくる場合）
            ID_BTN_CLOSE | 2 => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }
}

fn add_string(control: HWND, message: u32, text: &str) {
    let wide = HSTRING::from(text);
    unsafe {
        let _ = SendMessageW(control, message, None, Some(LPARAM(wide.as_ptr() as isize)));
    }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(control) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        unsafe {
            let _ = SetWindowTextW(control, &HSTRING::from(text));
        }
    }
}

/// 入力欄の中身（前後の空白は落とす）。
fn text_of(window: HWND, ctrl_id: i32) -> String {
    let Ok(control) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return String::new();
    };
    let len = unsafe { GetWindowTextLengthW(control) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let read = unsafe { GetWindowTextW(control, &mut buf) };
    String::from_utf16_lossy(&buf[..read as usize])
        .trim()
        .to_string()
}

fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    if let Ok(control) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        unsafe {
            let _ = SendMessageW(
                control,
                BM_SETCHECK,
                Some(WPARAM(if checked { BST_CHECKED } else { 0 })),
                None,
            );
        }
    }
}

fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    let Ok(control) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return false;
    };
    unsafe { SendMessageW(control, BM_GETCHECK, None, None).0 as usize == BST_CHECKED }
}

fn warn(window: HWND, text: &str) {
    unsafe {
        MessageBoxW(
            Some(window),
            &HSTRING::from(text),
            &HSTRING::from(crate::fl!("dialog-tag-rules-title")),
            MB_OK | MB_ICONWARNING,
        );
    }
}

/// 続けてよいかを尋ねる。既定は「OK」ではなく利用者の明示操作に委ねる（`MB_OKCANCEL`）。
fn confirm(window: HWND, text: &str) -> bool {
    let result = unsafe {
        MessageBoxW(
            Some(window),
            &HSTRING::from(text),
            &HSTRING::from(crate::fl!("dialog-tag-rules-title")),
            MB_OKCANCEL | MB_ICONWARNING,
        )
    };
    result == MESSAGEBOX_RESULT(1) // IDOK
}
