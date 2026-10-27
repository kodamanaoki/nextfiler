use std::cell::RefCell;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    HTREEITEM, ICC_TREEVIEW_CLASSES, ICC_UPDOWN_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    LVN_ITEMCHANGED, NM_TREEVIEW_ACTION, NMHDR, NMTREEVIEWW, TVC_BYMOUSE, TVE_COLLAPSE, TVE_EXPAND,
    TVGN_CARET, TVI_LAST, TVI_ROOT, TVIF_PARAM, TVIF_TEXT, TVINSERTSTRUCTW, TVINSERTSTRUCTW_0,
    TVITEMW, TVM_EXPAND, TVM_INSERTITEMW, TVM_SELECTITEM, TVN_SELCHANGEDW, TVS_HASBUTTONS,
    TVS_LINESATROOT, TVS_SHOWSELALWAYS, WC_TREEVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GWLP_WNDPROC, GetDlgItem, GetParent, GetPropW, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetPropW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_NOTIFY, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_CLIPSIBLINGS, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::config::ConfigStore;
use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

pub mod category;
pub mod layout;
pub mod panel;

use category::{CATEGORIES, PanelDeps};
use layout::{
    BUTTON_AREA_TOP, BUTTON_Y, DIALOG_CLIENT_HEIGHT, DIALOG_CLIENT_WIDTH, ID_PANEL_BASE,
    ID_SETTINGS_TREE, LEFT_PANE_WIDTH, scale_to_dpi as s,
};
use panel::{EmptyPanel, SettingsPanel, WM_SETTINGS_OPEN_CATEGORY};

struct DialogState {
    hwnd_tree: HWND,
    /// ツリーノード。インデックスは `CATEGORIES` の並び（＝パネル index）。選択に合わせて
    /// グループを開閉する（[`DialogState::expand_only_root_of`]）ために持つ。
    tree_items: Vec<HTREEITEM>,
    /// カテゴリパネル群。インデックスがツリーノードの lParam（パネル ID）に対応する。
    /// 各パネルは自身のコントロール HWND を保持し、値の read/write・再配置・
    /// フォント適用・コマンド処理を `SettingsPanel` 越しに自己完結で行う。
    panels: Vec<Box<dyn SettingsPanel>>,
    current_panel: usize,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    config_store: Arc<dyn ConfigStore>,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    /// migemo 辞書の読み込み状態（#864）。`MigemoState` は `Arc` 共有なので、
    /// これを複製してもメインウィンドウが持つものと同じスロットを指す。
    migemo: crate::presentation::windows::window_state::MigemoState,
}

impl DialogState {
    fn insert_tree_node(
        hwnd_tree: HWND,
        text: &str,
        parent: HTREEITEM,
        panel_idx: usize,
    ) -> HTREEITEM {
        unsafe {
            let mut text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let tv_item = TVITEMW {
                mask: TVIF_TEXT | TVIF_PARAM,
                pszText: windows::core::PWSTR(text_wide.as_mut_ptr()),
                cchTextMax: text_wide.len() as i32,
                lParam: LPARAM(panel_idx as isize),
                ..Default::default()
            };
            let mut insert_struct = TVINSERTSTRUCTW {
                hParent: parent,
                hInsertAfter: TVI_LAST,
                Anonymous: TVINSERTSTRUCTW_0 { item: tv_item },
            };
            let result = SendMessageW(
                hwnd_tree,
                TVM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut insert_struct as *mut _ as isize)),
            );
            HTREEITEM(result.0)
        }
    }

    /// カテゴリパネルの入れ物を 1 つ作る。
    ///
    /// **入れ物を作るのはここだけ**にしてある。`hosts_controls()` が要点で、付けないと
    /// パネル内のコントロールは `WS_TABSTOP` を持っていても `GetNextDlgTabItem` の候補に
    /// 入らず、Tab が OK とキャンセルだけを行き来する（#1681）。付け忘れではなく到達経路の
    /// 問題なので、スタイルを 1 つずつ見ても気付けない——縛りは
    /// `the_controls_inside_a_panel_container_join_the_tab_cycle` が実物の HWND で掛ける。
    ///
    /// `rect` はスケール済みの座標・サイズ。`visible` は起動時に見えているカテゴリだけ真で、
    /// 以降の切替は `switch_panel` の `ShowWindow` が行う。
    fn create_panel_container(
        window: HWND,
        dpi: u32,
        panel_id: i32,
        rect: (i32, i32, i32, i32),
        visible: bool,
    ) -> anyhow::Result<HWND> {
        let style = if visible {
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS
        } else {
            WS_CHILD | WS_CLIPSIBLINGS
        };

        ControlBuilder::new(window, dpi)
            .hosts_controls()
            .style(style)
            .rect_raw(rect.0, rect.1, rect.2, rect.3)
            .id(panel_id)
            .build()
    }

    /// `index` のノードが属するグループだけを開き、ほかのグループを畳む（#2589）。
    ///
    /// 全グループを開くと 52 行になり、ツリー（高さ ~446px）に収まらない。畳めばルート 14 行が
    /// 一度に見える。`index` 自身のグループは畳まないので、選択行がツリーから隠れることはない
    /// （選択を含むノードを畳むと選択が親へ移り、`TVN_SELCHANGED` がもう 1 度飛ぶ）。
    ///
    /// 開閉で飛ぶ `TVN_ITEMEXPANDING` / `TVN_ITEMEXPANDED` は、状態を借用中のこの呼び出しの中で
    /// 届くので `dialog_wnd_proc` の `try_borrow_mut` が失敗して既定処理（＝開閉を許す）へ落ちる。
    ///
    /// 選択の変化から呼ぶのはマウスで選んだときだけ（[`reshapes_tree`]）。
    fn expand_only_root_of(hwnd_tree: HWND, tree_items: &[HTREEITEM], index: usize) {
        let open = category::root_of(index);
        for (i, (spec, item)) in CATEGORIES.iter().zip(tree_items).enumerate() {
            if spec.parent.is_some() {
                continue;
            }
            let action = if i == open { TVE_EXPAND } else { TVE_COLLAPSE };
            unsafe {
                SendMessageW(
                    hwnd_tree,
                    TVM_EXPAND,
                    Some(WPARAM(action.0 as usize)),
                    Some(LPARAM(item.0)),
                );
            }
        }
    }

    /// ツリー・各カテゴリパネルを生成する。
    /// 戻り値: (ツリーの HWND, インデックス順のツリーノード, インデックス順のパネル群)。
    #[allow(clippy::type_complexity)]
    fn create_controls(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
        config_store: &Arc<dyn ConfigStore>,
        registered_folder_manager: &Arc<RegisteredFolderManager>,
        migemo: &crate::presentation::windows::window_state::MigemoState,
    ) -> anyhow::Result<(HWND, Vec<HTREEITEM>, Vec<Box<dyn SettingsPanel>>)> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES | ICC_UPDOWN_CLASS,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        let tree_style_val = WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_BORDER.0
                | WS_CLIPSIBLINGS.0
                | TVS_HASBUTTONS
                | TVS_LINESATROOT
                | TVS_SHOWSELALWAYS,
        );

        let hwnd_tree = ControlBuilder::new(window, dpi)
            .class(WC_TREEVIEWW)
            .style(tree_style_val)
            .rect(0, 0, LEFT_PANE_WIDTH, BUTTON_AREA_TOP)
            .id(ID_SETTINGS_TREE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &[ID_SETTINGS_TREE], h_font);

        let right_x = s(LEFT_PANE_WIDTH, dpi);
        let right_w = s(DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH, dpi);
        let right_h = s(BUTTON_AREA_TOP, dpi);

        // 以降はカテゴリ定義（category.rs の `CATEGORIES`）を走査するだけで、コンテナ・
        // ツリーノード・パネルが揃う。index（= ツリーノードの lParam = パネル ID）は
        // `CATEGORIES` の並び順そのもの。
        let mut containers: Vec<HWND> = Vec::with_capacity(CATEGORIES.len());
        for i in 0..CATEGORIES.len() {
            // 起動時に見えているのは先頭カテゴリのパネル（`current_panel` の初期値と対応）。
            containers.push(Self::create_panel_container(
                window,
                dpi,
                ID_PANEL_BASE + i as i32,
                (right_x, 0, right_w, right_h),
                i == 0,
            )?);
        }

        // ツリーノード挿入。親は `CATEGORIES` 上で必ず自分より前に定義されている
        // （`category::tests::parent_ids_exist_and_precede_children` が保証）ので、
        // 既に挿入済みのものから親 `HTREEITEM` を引ける。
        let mut items: Vec<(&'static str, HTREEITEM)> = Vec::with_capacity(CATEGORIES.len());
        for (i, spec) in CATEGORIES.iter().enumerate() {
            let parent = spec
                .parent
                .and_then(|parent_id| {
                    items
                        .iter()
                        .find(|(id, _)| *id == parent_id)
                        .map(|(_, item)| *item)
                })
                .unwrap_or(TVI_ROOT);
            // 表示名は実行時に決まるキーで引くため `fl!`（リテラル必須）ではなく `tr`。
            let item = Self::insert_tree_node(
                hwnd_tree,
                &crate::infrastructure::i18n::tr(spec.i18n_key),
                parent,
                i,
            );
            items.push((spec.id, item));
        }

        let tree_items: Vec<HTREEITEM> = items.iter().map(|(_, item)| *item).collect();
        // 開いておくのは初期選択（index 0）のグループだけ。以降は選択の変化に合わせて
        // `on_message` が開閉する。
        Self::expand_only_root_of(hwnd_tree, &tree_items, 0);
        unsafe {
            // 初期選択は先頭カテゴリ（index 0 = 起動時に可視のパネル）。
            if let Some((_, first)) = items.first() {
                SendMessageW(
                    hwnd_tree,
                    TVM_SELECTITEM,
                    Some(WPARAM(TVGN_CARET as usize)),
                    Some(LPARAM(first.0)),
                );
            }
        }

        let config = config_store.load();
        let deps = PanelDeps {
            config: &config,
            registered_folder_manager,
            migemo,
        };

        // パネルはツリーノードの lParam（= パネル ID）と一致する index 順に並べる。
        // コントロールを持たないグルーピング用の親カテゴリは EmptyPanel。
        let mut panels: Vec<Box<dyn SettingsPanel>> = Vec::with_capacity(CATEGORIES.len());
        for (spec, container) in CATEGORIES.iter().zip(containers) {
            panels.push(match spec.make_panel {
                Some(make) => make(container, h_font, dpi, &deps)?,
                None => Box::new(EmptyPanel::new(container)),
            });
        }

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        DialogHelper::create_ok_cancel_buttons(
            window,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            btn_xs[1],
            s(BUTTON_Y, dpi),
            h_font,
            dpi,
        )?;

        Ok((hwnd_tree, tree_items, panels))
    }

    /// パネルの依頼（[`WM_SETTINGS_OPEN_CATEGORY`]）で `index` のカテゴリへ移る（#2809）。
    ///
    /// `TVM_SELECTITEM` が同期で返す `TVN_SELCHANGED` は、状態を借用中のこの呼び出しの中で届くので
    /// `dialog_wnd_proc` の `try_borrow_mut` が失敗して既定処理へ落ちる——**パネルの切り替えは
    /// 通知に任せられない**ので、ここで自分で行う。開閉も同じ理由で先に済ませておく。
    ///
    /// 依頼したボタンは隠れるパネルの上にあり、フォーカスを持ったまま見えなくなる。キーボードの
    /// 行き場が無くなるので、フォーカスはツリーへ移す。
    fn open_category(&mut self, index: usize) {
        let Some(item) = self.tree_items.get(index).copied() else {
            return;
        };
        Self::expand_only_root_of(self.hwnd_tree, &self.tree_items, index);
        unsafe {
            SendMessageW(
                self.hwnd_tree,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(item.0)),
            );
        }
        self.switch_panel(index);
        unsafe {
            let _ = SetFocus(Some(self.hwnd_tree));
        }
    }

    fn switch_panel(&mut self, new_idx: usize) {
        if new_idx == self.current_panel || new_idx >= self.panels.len() {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.panels[self.current_panel].container(), SW_HIDE);
            let _ = ShowWindow(self.panels[new_idx].container(), SW_SHOW);
        }
        self.current_panel = new_idx;
    }

    /// ボタンを持つカテゴリパネルのサブクラスプロシージャ。
    ///
    /// 子ボタンの `WM_COMMAND` はコンテナ（パネル）へ届くが、コマンドを捌くのはダイアログ本体
    /// なので、そこへ転送する。転送しないとボタンが押しても無反応になる。
    unsafe extern "system" fn panel_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let old_proc = unsafe { GetPropW(window, w!("panel_old_proc")).0 as isize };

        if message == WM_COMMAND
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            let _ = unsafe { SendMessageW(parent, WM_COMMAND, Some(wparam), Some(lparam)) };
            return LRESULT(0);
        }

        // ListView の選択変更（#1409）だけは本体へも知らせる。横取りはせず、コンテナの既定処理
        // （テーマのサブクラスなど）にもそのまま渡す——戻り値に意味のある通知を潰さないため。
        if message == WM_NOTIFY
            && lparam.0 != 0
            && unsafe { (*(lparam.0 as *const NMHDR)).code } == LVN_ITEMCHANGED
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            let _ = unsafe { SendMessageW(parent, WM_NOTIFY, Some(wparam), Some(lparam)) };
        }

        unsafe {
            CallWindowProcW(
                Some(std::mem::transmute::<
                    isize,
                    unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                >(old_proc)),
                window,
                message,
                wparam,
                lparam,
            )
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        match Self::create_controls(
            window,
            self.h_font,
            self.dpi,
            &self.config_store.clone(),
            &self.registered_folder_manager.clone(),
            &self.migemo.clone(),
        ) {
            Ok((hwnd_tree, tree_items, panels)) => {
                self.hwnd_tree = hwnd_tree;
                self.tree_items = tree_items;
                self.panels = panels;

                // ボタンを持つパネル（登録フォルダーの追加/削除/並べ替え、ビューアーの「参照…」）は
                // パネル内の WM_COMMAND をダイアログ本体へ転送するようサブクラス化する。
                // 対象は index の直書きではなく各パネル自身の申告（`forwards_commands`）で決める
                // ——パネルを足すときに直す場所を 1 か所に保つため（#855）。
                // プロパティはウィンドウごとに独立なので、同じ名前を使い回してよい。
                for panel in self.panels.iter().filter(|p| p.forwards_commands()) {
                    let container = panel.container();
                    let old_proc = unsafe {
                        SetWindowLongPtrW(
                            container,
                            GWLP_WNDPROC,
                            Self::panel_subclass_proc as *const () as usize as isize,
                        )
                    };
                    unsafe {
                        let _ = SetPropW(
                            container,
                            w!("panel_old_proc"),
                            Some(HANDLE(old_proc as *mut _)),
                        );
                    }
                }
            }
            Err(e) => {
                log::error!("{}", e);
                return LRESULT(-1);
            }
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
        if message == WM_SETTINGS_OPEN_CATEGORY {
            self.open_category(wparam.0);
            return Some(LRESULT(0));
        }
        if message == WM_NOTIFY {
            let nmhdr = lparam.0 as *const NMHDR;
            if nmhdr.is_null() {
                return None;
            }
            let code = unsafe { (*nmhdr).code };
            if code == TVN_SELCHANGEDW {
                let nm_tree = lparam.0 as *const NMTREEVIEWW;
                if !nm_tree.is_null() {
                    let panel_idx = unsafe { (*nm_tree).itemNew.lParam.0 as usize };
                    self.switch_panel(panel_idx);
                    if reshapes_tree(unsafe { (*nm_tree).action }) {
                        Self::expand_only_root_of(self.hwnd_tree, &self.tree_items, panel_idx);
                    }
                }
                return Some(LRESULT(0));
            }
            // パネルの ListView から転送された選択変更（#1409。`panel_subclass_proc`）。
            if code == LVN_ITEMCHANGED {
                let id = unsafe { (*nmhdr).idFrom } as i32;
                for p in &self.panels {
                    if p.on_list_item_changed(window, id) {
                        break;
                    }
                }
                return Some(LRESULT(0));
            }
        }
        None
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        if id == const_id::ID_OK {
            // 未確定の入力を受け付けないパネルがあれば、保存せずそこを見せる。理由はパネルが
            // 自分で出している（`SettingsPanel::commit_pending`）。
            if let Some(index) = self.panels.iter().position(|p| !p.commit_pending()) {
                self.open_category(index);
                return LRESULT(0);
            }

            let mut config = self.config_store.load();

            // 各パネルが自身のコントロール値を config（および DPAPI）へ書き出す。
            // 同じ config セクションを触るパネルはどれも clone-modify-write するので、
            // 走査順（index 順）には依存しない（`category::CATEGORIES` の doc）。
            for p in &self.panels {
                p.write_to_config(&mut config);
            }

            if let Err(e) = self.config_store.save(&config) {
                log::error!("Failed to save config: {}", e);
            } else {
                // 全窓へ（#798）。テーマ・ペイン構成・ソートの適用は窓ローカルの仕事なので、
                // 親窓 1 つに送ると他の窓は再起動まで古い設定のままになる。
                crate::presentation::windows::window_registry::broadcast(|| {
                    crate::presentation::windows::main_window::app_message::AppMessage::SettingsChanged
                });
            }

            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            DialogHelper::restore_parent_and_close(window);
        } else {
            // 登録フォルダーパネルのボタン等、パネル固有のコマンドを委譲する。
            // 通知コードもそのまま渡す——ここで落とすと、共通ハンドラーで塞いだ穴
            // （#1946）がパネル 1 段下にそっくり残る。
            for p in &self.panels {
                if p.on_command(window, id, code) {
                    break;
                }
            }
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_SETTINGS_TREE, const_id::ID_OK, const_id::ID_CANCEL],
                new_font,
            );
            for p in &self.panels {
                p.apply_font(new_font);
            }
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.hwnd_tree,
                None,
                0,
                0,
                s(LEFT_PANE_WIDTH, dpi),
                s(BUTTON_AREA_TOP, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        let right_x = s(LEFT_PANE_WIDTH, dpi);
        let right_w = s(DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH, dpi);
        let right_h = s(BUTTON_AREA_TOP, dpi);
        for p in &self.panels {
            unsafe {
                let _ = SetWindowPos(
                    p.container(),
                    None,
                    right_x,
                    0,
                    right_w,
                    right_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            p.reposition(dpi);
        }

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        unsafe {
            for (btn_id, x) in [
                (const_id::ID_OK, btn_xs[0]),
                (const_id::ID_CANCEL, btn_xs[1]),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
                        s(30, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

pub struct SettingsDialog {
    parent: HWND,
    config_store: Arc<dyn ConfigStore>,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    migemo: crate::presentation::windows::window_state::MigemoState,
}

impl SettingsDialog {
    pub fn new(
        parent: HWND,
        config_store: Arc<dyn ConfigStore>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
        migemo: crate::presentation::windows::window_state::MigemoState,
    ) -> Self {
        Self {
            parent,
            config_store,
            registered_folder_manager,
            migemo,
        }
    }

    pub fn show(&self, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSettingsDialog");
        let title_str = crate::fl!("dialog-settings-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            hwnd_tree: HWND(null_mut()),
            tree_items: Vec::new(),
            panels: Vec::new(),
            current_panel: 0,
            h_font,
            owned_font: None,
            dpi,
            config_store: self.config_store.clone(),
            registered_folder_manager: self.registered_folder_manager.clone(),
            migemo: self.migemo.clone(),
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name,
            title: &title_str,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let _ = unsafe { Rc::from_raw(state_ptr) };

        Ok(())
    }
}

/// 選択の変化のうち、グループの開閉をやり直すもの（#2589）。**マウスで選んだときだけ。**
///
/// - `TVC_UNKNOWN` は、選択を含むグループを利用者が [-] で畳んだときにも来る（コントロールが
///   選択を親へ移す）。ここで開き直すと、畳む処理の最中に逆向きの `TVM_EXPAND` を入れ子で送り、
///   畳んだはずのグループが開き直る。
/// - `TVC_BYKEYBOARD` で開閉すると、↑ で前のグループの見出しへ移った瞬間にそこが開き、次の ↑ が
///   さらに上の見出しへ飛ぶので、↑ だけでは前のグループの子に一度も止まれない。キーボードでは
///   TreeView 標準の ← / → で開閉する。
fn reshapes_tree(action: NM_TREEVIEW_ACTION) -> bool {
    action == TVC_BYMOUSE
}

#[cfg(test)]
mod tests {
    use super::*;
    use panel::test_support::PanelHost;

    /// 開閉をやり直すのはマウスで選んだときだけ。キーボード・畳みに伴う移動（`TVC_UNKNOWN`）で
    /// 開閉すると、↑ で前のグループの子へ止まれない／畳んだグループが開き直る（#2589）。
    #[test]
    fn only_a_mouse_click_reshapes_the_tree() {
        use windows::Win32::UI::Controls::{TVC_BYKEYBOARD, TVC_UNKNOWN};
        assert!(reshapes_tree(TVC_BYMOUSE));
        assert!(!reshapes_tree(TVC_BYKEYBOARD));
        assert!(!reshapes_tree(TVC_UNKNOWN));
    }

    /// 実物の TreeView で、選んだノードのグループだけが開き、ほかのグループは畳まれる（#2589）。
    ///
    /// `root_of` の純粋関数テストだけでは、ルートを取り違えて開閉を送る先を誤っても、
    /// 畳み忘れても素通りする。開閉状態は `TVM_GETITEMSTATE` の `TVIS_EXPANDED` で読む。
    #[test]
    fn only_the_group_of_the_selected_node_stays_expanded() {
        use windows::Win32::UI::Controls::{TVIS_EXPANDED, TVM_GETITEMSTATE};

        unsafe {
            let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES,
            });
        }
        let host = PanelHost::visible();
        let tree = host.add_control(WC_TREEVIEWW, ID_PROBE);

        let mut items: Vec<HTREEITEM> = Vec::with_capacity(CATEGORIES.len());
        for (i, spec) in CATEGORIES.iter().enumerate() {
            let parent = spec
                .parent
                .and_then(|p| CATEGORIES.iter().position(|c| c.id == p))
                .map_or(TVI_ROOT, |pos| items[pos]);
            items.push(DialogState::insert_tree_node(tree, spec.id, parent, i));
        }
        let expanded_roots = || -> Vec<&str> {
            CATEGORIES
                .iter()
                .zip(&items)
                .filter(|(spec, item)| {
                    spec.parent.is_none()
                        && unsafe {
                            SendMessageW(
                                tree,
                                TVM_GETITEMSTATE,
                                Some(WPARAM(item.0 as usize)),
                                Some(LPARAM(TVIS_EXPANDED.0 as isize)),
                            )
                        }
                        .0 as u32
                            & TVIS_EXPANDED.0
                            != 0
                })
                .map(|(spec, _)| spec.id)
                .collect()
        };
        let index_of = |id: &str| CATEGORIES.iter().position(|c| c.id == id).unwrap();

        DialogState::expand_only_root_of(tree, &items, 0);
        assert_eq!(expanded_roots(), ["general"], "初期表示");

        DialogState::expand_only_root_of(tree, &items, index_of("layout"));
        assert_eq!(expanded_roots(), ["view"], "リーフを選ぶとそのグループだけ");

        DialogState::expand_only_root_of(tree, &items, index_of("customize"));
        assert_eq!(expanded_roots(), ["customize"], "グループを選ぶと自分だけ");
    }

    /// パネル内のコントロールを引くための id（実物のパネルとは無関係の任意の値。ただし
    /// `PanelHost` が建てるボタン帯の `ID_OK` / `ID_CANCEL` とは重ねない）。
    const ID_PROBE: i32 = 9001;

    /// #1681: パネル内のコントロールが Tab 巡回に入る。
    ///
    /// 測るのは**スタイルビットではなく到達可能性**——欠けていたときも子は `WS_TABSTOP` を
    /// 持っていたので、ビットを 1 つずつ見る検査では素通りする。
    #[test]
    fn the_controls_inside_a_panel_container_join_the_tab_cycle() {
        let host = PanelHost::visible();
        let control = host.add_control(w!("BUTTON"), ID_PROBE);

        assert_eq!(
            host.next_tab_item(host.start()),
            control,
            "パネル内のコントロールへ Tab が届かない"
        );
    }

    /// 隠れているカテゴリのコントロールは巡回に混ざらない。`switch_panel` は入れ物ごと
    /// `ShowWindow` するので、**不可視の入れ物には降りない**という性質にそのまま乗っている。
    /// 乗っている以上、性質のほうを固定しておく。
    #[test]
    fn a_hidden_panel_keeps_its_controls_out_of_the_cycle() {
        let host = PanelHost::hidden();
        let control = host.add_control(w!("BUTTON"), ID_PROBE);

        let next = host.next_tab_item(host.start());
        assert_ne!(
            next, control,
            "隠れたパネルのコントロールが巡回に入っている"
        );
        assert_eq!(
            next,
            host.ok(),
            "巡回先が入れ物を飛ばしてボタン帯へ行かない"
        );
    }

    /// #1697: パネルの群がボタン帯まで伸びていない。
    ///
    /// 入れ物を越えて伸びると、パネル末尾のコントロールから下矢印で OK へ抜ける
    /// （Issue の実測はここからさらにキャンセル・カテゴリツリーまで進んだ）。
    #[test]
    fn the_arrow_key_cycle_does_not_reach_the_button_row_from_a_panel() {
        let host = PanelHost::visible();
        let control = host.add_control(w!("BUTTON"), ID_PROBE);

        assert_eq!(
            host.next_group_item(control),
            control,
            "パネル内のコントロールから矢印キーでボタン帯へ抜ける"
        );
        assert_eq!(
            host.next_group_item(host.ok()),
            host.cancel(),
            "ボタン帯の中では矢印キーで隣へ移る"
        );
        assert_eq!(
            host.next_group_item(host.cancel()),
            host.ok(),
            "ボタン帯から先頭へ折り返さない（群がパネル側まで伸びている）"
        );
    }

    /// #1697: 群を閉じる役目は**パネルの外にもある**。
    ///
    /// パネルの末尾がラジオ群だと、群を閉じる後続のコントロールがパネル内に無い。実測では
    /// このとき OK 側の `WS_GROUP` が無いと群がコンテナを越えて OK まで伸びた——**パネルの
    /// 先頭を閉じるだけでは足りない**。ボタン帯もビルダー既定で閉じているので成り立つ。
    #[test]
    fn a_radio_group_at_the_end_of_a_panel_is_closed_by_the_button_row() {
        let host = PanelHost::visible();
        let first = host.add_control(w!("BUTTON"), ID_PROBE);
        let member = host.add_group_member(w!("BUTTON"), ID_PROBE + 1);

        assert_eq!(
            host.next_group_item(member),
            first,
            "末尾のラジオ群がボタン帯まで伸びている"
        );
    }
}
