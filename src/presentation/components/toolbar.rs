//! コマンドバー（#677）。Windows 11 Explorer のコマンドバー相当。
//!
//! 素の `BS_PUSHBUTTON` を並べる代わりに、帯そのものを 1 枚の自前描画ウィンドウにする。
//! 通常時は背景と一体のフラットなアイコン、hover / pressed で角丸バックプレート、
//! 実行不能なコマンドはグレーアウト、低頻度コマンドは「…」オーバーフローメニューへ。
//!
//! **子ウィンドウを持たない**のは見た目のためだけではない。ヘッダー帯へ Mica を広げる
//! （#822）には、帯を覆う GDI の子コントロールが居ないことが前提になる。ドライブコンボ
//! （`DriveBar`）だけは機能・位置を維持するため子のまま残している。
//!
//! コマンドの実体は [`menu`](crate::presentation::components::menu) の `IDM_*` で、クリックは
//! `WM_COMMAND(IDM_*)` を親へ送るだけ。メニュー／コマンドパレット（#42）と同じ経路のため、
//! コマンドバー専用のディスパッチも専用の ID 空間も持たない。

use crate::presentation::components::drive_bar::DriveBar;
use crate::presentation::components::specs::DriveBarOperation;
use crate::presentation::components::tooltip::Tooltip;
use crate::presentation::constants::layout::{
    COMMAND_BAR_BUTTON_GAP, COMMAND_BAR_BUTTON_SIZE, COMMAND_BAR_DRIVE_WIDTH,
    COMMAND_BAR_ICON_SIZE, COMMAND_BAR_SEPARATOR_HEIGHT, COMMAND_BAR_SEPARATOR_MARGIN,
};
use crate::presentation::glyph_icon::{self, glyph};
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::{CommandBarColors, DriveBarColors};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    GWLP_USERDATA, GetWindowLongPtrW, HICON, IDC_ARROW, LoadCursorW, RegisterClassExW,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ERASEBKGND,
    WM_GETDLGCODE, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_SETFOCUS, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

mod accessible;
pub mod commands;
mod event_handler;
mod renderer;
mod state;

pub use commands::CommandContext;
use commands::{CommandBarEntry, CommandBarLayout, OverflowItem};
use state::{ButtonItem, ButtonLayout, CommandBarState};

/// ウィンドウクラス名。登録・生成・[`accessible`] のクラス照合の単一の定義元。
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerCommandBar");

/// hover のフェード（#682）を進める `SetTimer` の ID。このバーが張る唯一のタイマー。
const HOVER_FADE_TIMER_ID: usize = 1;

/// バーのクライアント座標で、`rect` の中央に `size` 四方の矩形を作る。
fn centered(rect: RECT, size: i32) -> RECT {
    let left = rect.left + (rect.right - rect.left - size) / 2;
    let top = rect.top + (rect.bottom - rect.top - size) / 2;
    RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

pub struct Toolbar {
    handle: HWND,
    /// メインウィンドウ。構成が変わったときにツールチップを作り直す（[`Self::set_layout`]）のに使う。
    parent: HWND,
    state: Box<CommandBarState>,
    /// 現在の実効構成（#2604）。主ボタンは `state.buttons` / `state.group_breaks` へ展開済みで、
    /// 「…」の中身（`overflow`）はメニューを開くたびにここから組む。
    layout: CommandBarLayout,
    /// 最後に [`Self::resize`] で受け取った位置と大きさ。構成の差し替えで並べ直すのに使う。
    bounds: Option<(i32, i32, i32, i32)>,
    drive_bar: Option<DriveBar>,
    tooltip: Option<Tooltip>,
}

/// 実効構成の主ボタン列から、帯のボタン実体と区切り位置を作る。
///
/// 可否は `context` から引く。生成直後は既定の文脈（何も選んでいない）で、構成の差し替え
/// （[`Toolbar::set_layout`]）では最後に受け取った文脈で決まる——差し替えた瞬間に全ボタンが
/// 押せる／押せない状態へ化けないようにする。
fn buttons_for(
    layout: &CommandBarLayout,
    context: &CommandContext,
) -> (Vec<ButtonItem>, Vec<usize>) {
    let (ids, breaks) = commands::split_primary(&layout.primary);
    let buttons = ids
        .into_iter()
        .map(|id| ButtonItem {
            id,
            enabled: commands::is_enabled(id, context),
            icon: None,
            icon_disabled: None,
        })
        .collect();
    (buttons, breaks)
}

/// 「…」を押せるか。載せるコマンドが 1 つも無い構成（`[command_bar] overflow = []`、#2604）では
/// 押しても空のメニューが即座に閉じるだけなので、無効（グレーアウト・読み上げでも利用不可）にする。
/// 置き場所自体は残す——帯の配置は「主ボタン + 「…」」を前提に組まれている（`overflow_index`）。
fn overflow_enabled(layout: &CommandBarLayout) -> bool {
    layout
        .overflow
        .iter()
        .any(|e| matches!(e, CommandBarEntry::Command(_)))
}

impl Toolbar {
    pub fn new(parent: HWND, drive_bar_id: i32) -> Result<Self, windows::core::Error> {
        let handle = unsafe { Self::create_window(parent)? };
        Self::apply_accessible_name_to(handle);

        // 起動時は `main` が `binding::init_from_config` を済ませてからウィンドウを作るので、
        // ここで引くのは `[command_bar]` を反映した実効構成。
        let layout = crate::presentation::keyboard::binding::command_bar();
        let (mut buttons, group_breaks) = buttons_for(&layout, &CommandContext::default());
        // 可否が届くまでは無効。押せてしまうより、押せないほうが害が小さい。
        for b in &mut buttons {
            b.enabled = false;
        }
        let colors = CommandBarColors::default();
        let mut state = Box::new(CommandBarState {
            buttons,
            group_breaks,
            overflow: ButtonItem {
                id: 0,
                enabled: overflow_enabled(&layout),
                icon: None,
                icon_disabled: None,
            },
            layouts: Vec::new(),
            primary_shown: 0,
            separators: Vec::new(),
            hover: WindowHoverFade::new(HOVER_FADE_TIMER_ID),
            pressed: None,
            focused: None,
            tracking_mouse: false,
            context: CommandContext::default(),
            colors,
            dpi: 96,
            mica_active: false,
            last_a11y: Default::default(),
        });

        unsafe {
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut CommandBarState as isize,
            );
        }

        let drive_bar = DriveBar::new(parent, drive_bar_id).ok();
        // ツールは主ボタン + 「…」の 1 個。
        let tooltip = Tooltip::new(parent, handle, state.buttons.len() + 1);

        let mut slf = Self {
            handle,
            parent,
            state,
            layout,
            bounds: None,
            drive_bar,
            tooltip,
        };
        // テーマ確定前の暫定描画。確定後に apply_theme で正しい色・DPI へ差し替わる。
        slf.rebuild_icons();
        slf.refresh_tooltips();
        Ok(slf)
    }

    unsafe fn create_window(parent: HWND) -> Result<HWND, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // 全面を WM_PAINT で塗るため背景ブラシは持たない。
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視

            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                // WS_CLIPSIBLINGS: ドライブコンボは帯を覆う**兄弟**ウィンドウ（親の子）
                // なので、これが無いとバーの WM_PAINT がコンボの上を塗ってちらつく。
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_CLIPCHILDREN.0
                        | WS_CLIPSIBLINGS.0
                        | WS_TABSTOP.0,
                ),
                0,
                0,
                100,
                40,
                Some(parent),
                None,
                Some(h_instance.into()),
                None,
            )
        }
    }

    /// ウィンドウプロシージャ本体。
    ///
    /// メッセージ処理そのものは [`Self::dispatch`] が行い、ここでは処理後に支援技術への
    /// WinEvent を出す（#1222）。変化させた側に通知を覚えさせず、毎メッセージ後に現在値を
    /// 導出して前回と比べる（#802 の一覧ビューと同型）。
    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = unsafe { Self::dispatch(window, message, wparam, lparam) };
        accessible::notify_changes(window);
        result
    }

    unsafe fn dispatch(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            // 支援技術からの問い合わせ（#1222）。ボタンを公開するのは `OBJID_CLIENT` だけで、
            // ウィンドウ枠は既定の標準オブジェクトに任せる。状態がまだ無くても答えられるよう
            // `state_ptr` の判定より前に置く。
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut CommandBarState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }

            match message {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => renderer::paint(window, &*state_ptr),
                WM_MOUSEMOVE => event_handler::handle_mouse_move(
                    &mut *state_ptr,
                    window,
                    message,
                    wparam,
                    lparam,
                ),
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(&mut *state_ptr, window),
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::handle_hover_fade_tick(&mut *state_ptr, window)
                }
                WM_LBUTTONDOWN => {
                    event_handler::handle_lbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_LBUTTONUP => event_handler::handle_lbutton_up(&mut *state_ptr, window, lparam),
                WM_GETDLGCODE => event_handler::handle_getdlgcode(),
                WM_KEYDOWN => {
                    event_handler::handle_key_down(&mut *state_ptr, window, message, wparam, lparam)
                }
                WM_SETFOCUS => event_handler::handle_set_focus(&mut *state_ptr, window),
                WM_KILLFOCUS => event_handler::handle_kill_focus(&mut *state_ptr, window),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    pub fn get_drive_bar(&self) -> Option<&DriveBar> {
        self.drive_bar.as_ref()
    }

    /// 支援技術向けの名前（#802）を帯へ載せる。ボタンは自前描画で子ウィンドウを持たないため、
    /// 個々のボタンの公開は後続 Issue。まずは帯自体に名前を付ける。
    ///
    /// **生成時とロケール切替（#1667）の両方がここを通る。** 生成の途中（`Self` を組む前）にも
    /// 呼ぶため、`&self` ではなく HWND を受ける関連関数にしてある。
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-command-bar"),
        );
    }

    fn scale(&self, px: i32) -> i32 {
        px * self.state.dpi as i32 / 96
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// 現在のテーマ色・DPI で全ボタンのグリフを描き直す。有効時・無効時の 2 色分を持つ。
    fn rebuild_icons(&mut self) {
        let icon_px = self.scale(COMMAND_BAR_ICON_SIZE);
        let (normal, disabled) = (self.state.colors.icon, self.state.colors.icon_disabled);

        for item in self.state.buttons.iter_mut() {
            // グリフはレジストリから引く。`[command_bar]`（#2604）で glyph を持たないコマンドも
            // 置けるので、無ければ仮グリフ（ユーザー定義コマンドはターミナル）。「…」へ
            // フォールバックすると、そのボタンが「…」と見分けられなくなる。
            let g = commands::glyph_for(item.id);
            replace_icon(&mut item.icon, g, icon_px, normal);
            replace_icon(&mut item.icon_disabled, g, icon_px, disabled);
        }
        replace_icon(&mut self.state.overflow.icon, glyph::MORE, icon_px, normal);
        replace_icon(
            &mut self.state.overflow.icon_disabled,
            glyph::MORE,
            icon_px,
            disabled,
        );
    }

    /// 配色・DPI・フォントを反映する。DPI 変更とテーマ切替の双方から呼ばれる。
    ///
    /// `drive_colors` は DriveBar（#832）用の別配色。DriveBar は Mica 帯上の不透明な島として
    /// 描くため、コマンドバー本体（背景と一体）とは配色の導出が異なる。`menu_style` は
    /// DriveBar のドロップダウン（自前ポップアップ、#853）の見た目で、DriveBar へそのまま渡す。
    pub fn apply_theme(
        &mut self,
        colors: CommandBarColors,
        drive_colors: DriveBarColors,
        menu_style: crate::presentation::components::popup_menu::MenuPopupStyle,
        dpi: u32,
        font: HFONT,
    ) {
        self.state.colors = colors;
        self.state.dpi = dpi;
        self.rebuild_icons();
        if let Some(db) = &self.drive_bar {
            db.apply_theme(drive_colors, menu_style, dpi, font);
        }
        // 言語切替でもツールチップ文言が変わるため、ここで一緒に張り替える。キー割当の変更
        // （#2372）もこの張り替えで表記へ届く——`SettingsChanged` が実効束縛表を作り直してから
        // `apply_theme_all` 経由でここへ来る順序に依存している。
        self.refresh_tooltips();
        self.invalidate();
    }

    /// コマンドの実行可否を更新する。変化が無ければ再描画しない。
    pub fn set_command_context(&mut self, context: CommandContext) {
        if self.state.context == context {
            return;
        }
        self.state.context = context;
        for item in &mut self.state.buttons {
            item.enabled = commands::is_enabled(item.id, &context);
        }
        // 無効になったボタンに hover / 押下 / フォーカスを残さない（押しても何も起きない
        // ボタンがフォーカス枠を持ったままになる）。
        if self
            .state
            .hover
            .target()
            .is_some_and(|i| !self.state.enabled_at(i))
        {
            self.state
                .hover
                .set_target(self.handle, None, self.state.colors.high_contrast);
        }
        self.state.pressed = self.state.pressed.filter(|&i| self.state.enabled_at(i));
        self.state.focused = self.state.focused.filter(|&i| self.state.enabled_at(i));

        self.invalidate();
    }

    /// 「…」に載せる行を、現在の文脈での可否付きで順に返す（区切り線を含む、#2604）。
    /// メニューの構築（i18n 文言）は親側が行うため、id と可否だけを渡す。
    pub fn overflow_items(&self) -> Vec<OverflowItem> {
        self.layout
            .overflow
            .iter()
            .map(|e| match *e {
                CommandBarEntry::Command(id) => OverflowItem::Command {
                    id,
                    enabled: commands::is_enabled(id, &self.state.context),
                },
                CommandBarEntry::Separator => OverflowItem::Separator,
            })
            .collect()
    }

    /// 実効構成（#2604）を差し替える。同じ構成なら何もしない。
    ///
    /// 設定の変更（`SettingsChanged`）で `binding::reload_from_config` の**後に**呼ぶこと。
    /// ユーザー定義コマンドの id は実効表の版ごとの slot なので、表と同じ版の構成でなければ
    /// 押したボタンが別のコマンドへ解ける。
    ///
    /// 主ボタンの添字はすべて新しい並びでは別物を指すので、hover・押下・フォーカスは捨てる。
    /// ツールチップはツールの数を生成時に決める作り（[`Tooltip::new`]）なので作り直す。
    pub fn set_layout(&mut self, layout: CommandBarLayout) {
        if self.layout == layout {
            return;
        }
        let (buttons, group_breaks) = buttons_for(&layout, &self.state.context);
        self.state.overflow.enabled = overflow_enabled(&layout);
        self.layout = layout;
        self.state
            .hover
            .set_target(self.handle, None, self.state.colors.high_contrast);
        for mut old in self.state.replace_buttons(buttons, group_breaks) {
            replace_icon_none(&mut old.icon);
            replace_icon_none(&mut old.icon_disabled);
        }

        self.tooltip = None;
        self.tooltip = Tooltip::new(self.parent, self.handle, self.state.buttons.len() + 1);
        self.rebuild_icons();
        match self.bounds {
            // 位置が決まっていれば並べ直す（`resize` がツールチップの矩形も張り直す）。
            Some((x, y, width, height)) => self.resize(x, y, width, height),
            None => {
                self.refresh_tooltips();
                self.invalidate();
            }
        }
    }

    pub fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.bounds = Some((x, y, width, height));
        let btn = self.scale(COMMAND_BAR_BUTTON_SIZE).min(height);
        let gap = self.scale(COMMAND_BAR_BUTTON_GAP);
        let icon_px = self.scale(COMMAND_BAR_ICON_SIZE);
        let drive_width = self.scale(COMMAND_BAR_DRIVE_WIDTH);

        // バー自体は帯全体を占める（親の地と同色で塗るため、余白も自分で持って構わない）。
        unsafe {
            let _ = SetWindowPos(self.handle, None, x, y, width, height, SWP_NOZORDER);
        }

        // DriveBar（#832）だけは子ウィンドウのまま。バーの外（親の座標系）に置く。
        // 島の高さはボタンと揃え、帯の中で縦中央に置く。ドロップダウンは別窓（自前ポップアップ、
        // #853）のため、ウィンドウ自体はフィールド高で足りる。
        if let Some(db) = &self.drive_bar {
            db.resize(x, y + (height - btn) / 2, drive_width, btn);
        }

        self.recompute_layout(drive_width + gap, width, height, btn, gap, icon_px);
        self.refresh_tooltips();
        self.invalidate();
    }

    /// ボタン・区切り線の配置を計算する。バーのクライアント座標で組み立てる。
    ///
    /// 並びは既定で `[ドライブコンボの右] ナビ群 | ファイル操作群… | 「…」`。群の境目は
    /// 実効構成の区切り線（`state.group_breaks`、#1038 / #2604）。区切り線と「…」を置く幅が
    /// 無ければ、入るところまでのボタンだけを配置する（はみ出して描くよりは落とす）。
    fn recompute_layout(
        &mut self,
        start_x: i32,
        width: i32,
        height: i32,
        btn: i32,
        gap: i32,
        icon_px: i32,
    ) {
        self.state.layouts.clear();
        self.state.separators.clear();
        self.state.primary_shown = 0;

        let top = (height - btn) / 2;
        let sep_margin = self.scale(COMMAND_BAR_SEPARATOR_MARGIN);
        let sep_height = self.scale(COMMAND_BAR_SEPARATOR_HEIGHT);
        // 主ボタンの右に「区切り線 + 「…」」を必ず置けるよう、その分の幅を先に確保する。
        let reserved = sep_margin * 2 + 1 + btn;

        // `left` から始まる 1px の罫線。高さはボタンより短くして帯に馴染ませる。
        let sep_rect = |left: i32| RECT {
            left,
            top: top + (btn - sep_height) / 2,
            right: left + 1,
            bottom: top + (btn - sep_height) / 2 + sep_height,
        };

        let mut cursor = start_x;
        let push = |state: &mut CommandBarState, left: i32| {
            let rect = RECT {
                left,
                top,
                right: left + btn,
                bottom: top + btn,
            };
            state.layouts.push(ButtonLayout {
                rect,
                icon_rect: centered(rect, icon_px),
            });
        };

        for i in 0..self.state.buttons.len() {
            // 群の境目（#1038）では、ボタン間の間隔を「余白 + 罫線 + 余白」へ置き換える。
            let group_break = i > 0 && self.state.group_breaks.contains(&i);
            let (sep_x, left) = if group_break {
                let x = cursor - gap + sep_margin;
                (Some(x), x + 1 + sep_margin)
            } else {
                (None, cursor)
            };
            // 幅が足りなければ罫線ごと落とす（ボタンの無い罫線が宙に浮くのを防ぐ）。
            if left + btn + reserved > width {
                break;
            }
            if let Some(x) = sep_x {
                self.state.separators.push(sep_rect(x));
            }
            push(&mut self.state, left);
            cursor = left + btn + gap;
        }
        self.state.primary_shown = self.state.layouts.len();

        // 主ボタンを 1 個も置かない構成（`[command_bar] primary = []`、#2604）では、罫線を引かず
        // 「…」だけを先頭へ置く。左に群が無いので罫線は宙に浮く。
        if self.state.buttons.is_empty() {
            if start_x + btn <= width {
                push(&mut self.state, start_x);
            }
            return;
        }

        // 主ボタンが 1 個も入らないほど狭ければ「…」も置かない（罫線もこの時点で空）。
        if self.state.layouts.is_empty() {
            return;
        }

        let sep_x = cursor - gap + sep_margin;
        self.state.separators.push(sep_rect(sep_x));

        push(&mut self.state, sep_x + 1 + sep_margin);
    }

    /// ツールチップの当たり矩形と文言を現在のレイアウトへ合わせる。
    ///
    /// ツールはバー自身（`TTF_SUBCLASS` の `hwnd`）へ紐づけているため、矩形は**バーの
    /// クライアント座標**で渡す。親の座標へ換算してはいけない。
    ///
    /// 幅が足りず落としたボタンのツールは、矩形を空にして当たらなくする（前回の矩形が
    /// 残ると、そこに居ない ボタンのツールチップが出る）。
    fn refresh_tooltips(&mut self) {
        let Some(tooltip) = &mut self.tooltip else {
            return;
        };
        let shown = self.state.primary_shown;
        let primary_count = self.state.buttons.len();
        // ツールは「主ボタン全部 + 「…」」ぶん登録済み。表示中のものへ順に割り当てる。
        for i in 0..primary_count + 1 {
            // 「…」のツールは登録順の末尾に固定し、配置は現在の末尾から取る。
            let (layout_index, is_overflow) = if i == primary_count {
                (shown, true)
            } else {
                (i, false)
            };
            let rect = self
                .state
                .layouts
                .get(layout_index)
                .filter(|_| is_overflow || i < shown)
                .map(|l| l.rect)
                .unwrap_or_default();
            let text = tooltip_text(&self.state.buttons, i);
            tooltip.set_tool(i, rect, &text);
        }
    }
}

/// ボタン `index`（`buttons.len()` なら「…」）のツールチップ文言。ショートカットがあるコマンドは
/// 併記する。
///
/// 表示名は [`commands::label`]（内蔵はレジストリ、ユーザー定義コマンドはエイリアス）。
fn tooltip_text(buttons: &[ButtonItem], index: usize) -> String {
    if index == buttons.len() {
        return crate::fl!("cmd-overflow");
    }
    let Some(id) = buttons.get(index).map(|b| b.id) else {
        return String::new();
    };
    let name = commands::label(id);
    if name.is_empty() {
        return name;
    }
    match crate::presentation::command_registry::shortcut_label(id) {
        Some(keys) => format!("{name} ({keys})"),
        None => name,
    }
}

/// `slot` のアイコンを破棄して空にする。
fn replace_icon_none(slot: &mut Option<HICON>) {
    if let Some(old) = slot.take() {
        unsafe {
            let _ = DestroyIcon(old);
        }
    }
}

/// `slot` のアイコンを描き直す。古いアイコンは破棄する。
fn replace_icon(
    slot: &mut Option<HICON>,
    codepoint: u16,
    size: i32,
    color: windows::Win32::Foundation::COLORREF,
) {
    replace_icon_none(slot);
    *slot = glyph_icon::render_hicon(codepoint, size, color);
}

impl super::specs::ToolbarOperation for Toolbar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
        }
    }

    fn get_drive_bar(&self) -> Option<&dyn super::specs::DriveBarOperation> {
        self.drive_bar
            .as_ref()
            .map(|db| db as &dyn super::specs::DriveBarOperation)
    }

    fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.resize(x, y, width, height);
    }

    fn apply_theme(
        &mut self,
        colors: CommandBarColors,
        drive_colors: DriveBarColors,
        menu_style: crate::presentation::components::popup_menu::MenuPopupStyle,
        dpi: u32,
        font: HFONT,
    ) {
        self.apply_theme(colors, drive_colors, menu_style, dpi, font);
    }

    fn set_command_context(&mut self, context: CommandContext) {
        self.set_command_context(context);
    }

    fn overflow_items(&self) -> Vec<OverflowItem> {
        self.overflow_items()
    }

    fn set_layout(&mut self, layout: CommandBarLayout) {
        self.set_layout(layout);
    }

    fn set_mica_active(&mut self, active: bool) {
        if self.state.mica_active != active {
            self.state.mica_active = active;
            self.invalidate();
        }
        // DriveBar（#832）も同じ帯上にあり、Mica 可否で島の描き方を変える。変化検出は
        // DriveBar 側が持つため無条件に伝える。
        if let Some(db) = &self.drive_bar {
            db.set_mica_active(active);
        }
    }
}

impl Drop for Toolbar {
    fn drop(&mut self) {
        // ウィンドウ破棄後に dangling pointer が読まれないよう先に切る。
        unsafe {
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
        }
        // 進行中の hover フェード（#682）のタイマーを落とす。`GWLP_USERDATA` を切った後に
        // `WM_TIMER` が来ても状態を引けず素通りするだけだが、張りっぱなしにはしない。
        self.state.hover.stop(self.handle);
        for item in self
            .state
            .buttons
            .iter_mut()
            .chain(std::iter::once(&mut self.state.overflow))
        {
            for slot in [&mut item.icon, &mut item.icon_disabled] {
                if let Some(icon) = slot.take() {
                    unsafe {
                        let _ = DestroyIcon(icon);
                    }
                }
            }
        }
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 既定構成の主ボタン数。
    fn primary_len() -> usize {
        commands::split_primary(&commands::default_layout().primary)
            .0
            .len()
    }

    /// 既定構成の区切り位置（#1038 の群の境目）。
    fn default_breaks() -> Vec<usize> {
        commands::split_primary(&commands::default_layout().primary).1
    }

    /// HWND を必要としないダミーの Toolbar を組み立てる。レイアウト計算だけを検証する。
    fn make_toolbar(dpi: u32) -> Toolbar {
        make_toolbar_with(dpi, commands::default_layout())
    }

    /// `layout` を構成に持つダミーの Toolbar。全ボタン有効。
    fn make_toolbar_with(dpi: u32, layout: CommandBarLayout) -> Toolbar {
        let (mut buttons, group_breaks) = buttons_for(&layout, &CommandContext::default());
        for b in &mut buttons {
            b.enabled = true;
        }
        Toolbar {
            handle: HWND(std::ptr::null_mut()),
            parent: HWND(std::ptr::null_mut()),
            layout,
            bounds: None,
            drive_bar: None,
            tooltip: None,
            state: Box::new(CommandBarState {
                buttons,
                group_breaks,
                overflow: ButtonItem {
                    id: 0,
                    enabled: true,
                    icon: None,
                    icon_disabled: None,
                },
                layouts: Vec::new(),
                primary_shown: 0,
                separators: Vec::new(),
                hover: WindowHoverFade::new(HOVER_FADE_TIMER_ID),
                pressed: None,
                focused: None,
                tracking_mouse: false,
                context: CommandContext::default(),
                colors: CommandBarColors::default(),
                dpi,
                mica_active: false,
                last_a11y: Default::default(),
            }),
        }
    }

    /// 実レイアウトと同じ引数で recompute_layout を呼ぶ（resize は HWND を触るため使えない）。
    fn layout(tb: &mut Toolbar, width: i32, height: i32) {
        let btn = tb.scale(COMMAND_BAR_BUTTON_SIZE).min(height);
        let gap = tb.scale(COMMAND_BAR_BUTTON_GAP);
        let icon = tb.scale(COMMAND_BAR_ICON_SIZE);
        let start = tb.scale(COMMAND_BAR_DRIVE_WIDTH) + gap;
        tb.recompute_layout(start, width, height, btn, gap, icon);
    }

    #[test]
    fn lays_out_every_button_plus_overflow_when_wide() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);

        // 主ボタン全部 + 「…」
        assert_eq!(tb.state.layouts.len(), primary_len() + 1);
        // 群の境目（#1038）ぶん + 「…」の手前の 1 本。
        assert_eq!(tb.state.separators.len(), default_breaks().len() + 1);
        assert_eq!(tb.state.overflow_index(), primary_len());
    }

    #[test]
    fn buttons_start_right_of_the_drive_combo() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        assert_eq!(
            tb.state.layouts[0].rect.left,
            COMMAND_BAR_DRIVE_WIDTH + COMMAND_BAR_BUTTON_GAP
        );
    }

    #[test]
    fn buttons_are_evenly_spaced_and_square() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        for (i, w) in tb
            .state
            .layouts
            .windows(2)
            .take(primary_len() - 1)
            .enumerate()
        {
            // 群の境目（#1038）だけは、間隔が「余白 + 罫線 + 余白」へ広がる。
            let expected = if default_breaks().contains(&(i + 1)) {
                COMMAND_BAR_BUTTON_SIZE + COMMAND_BAR_SEPARATOR_MARGIN * 2 + 1
            } else {
                COMMAND_BAR_BUTTON_SIZE + COMMAND_BAR_BUTTON_GAP
            };
            assert_eq!(w[1].rect.left - w[0].rect.left, expected);
        }
        for l in &tb.state.layouts {
            assert_eq!(l.rect.right - l.rect.left, COMMAND_BAR_BUTTON_SIZE);
            assert_eq!(l.rect.bottom - l.rect.top, COMMAND_BAR_BUTTON_SIZE);
        }
    }

    #[test]
    fn separator_sits_between_last_button_and_overflow() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        // 「…」の手前の 1 本は常に最後（群の境目より右）。
        let sep = *tb.state.separators.last().expect("separator");
        let last_primary = tb.state.layouts[primary_len() - 1].rect;
        let overflow = tb.state.layouts[tb.state.overflow_index()].rect;

        assert!(
            sep.left >= last_primary.right,
            "separator must follow the buttons"
        );
        assert!(
            sep.right <= overflow.left,
            "separator must precede the overflow button"
        );
        assert_eq!(sep.right - sep.left, 1, "separator is a hairline");
        assert_eq!(sep.bottom - sep.top, COMMAND_BAR_SEPARATOR_HEIGHT);
    }

    /// 群の境目の罫線が、左隣のボタンと右隣のボタンの間に入ること（#1038）。
    #[test]
    fn group_separator_sits_between_the_two_groups() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);

        for (n, &brk) in default_breaks().iter().enumerate() {
            let sep = tb.state.separators[n];
            let left_of = tb.state.layouts[brk - 1].rect;
            let right_of = tb.state.layouts[brk].rect;
            assert!(sep.left >= left_of.right, "罫線は左の群より右");
            assert!(sep.right <= right_of.left, "罫線は右の群より左");
            assert_eq!(sep.right - sep.left, 1, "罫線は 1px");
            assert_eq!(sep.bottom - sep.top, COMMAND_BAR_SEPARATOR_HEIGHT);
        }
    }

    /// 群の境目のボタンが幅不足で落ちたら、その罫線も出さないこと（#1038）。
    /// 罫線だけが宙に浮くと「ここにボタンがあるはず」という誤読になる。
    #[test]
    fn dropped_group_break_does_not_leave_a_dangling_separator() {
        let brk = default_breaks()[0];
        // 境目の直前まで（brk 個）はちょうど入り、境目のボタンは入らない幅。
        let start = COMMAND_BAR_DRIVE_WIDTH + COMMAND_BAR_BUTTON_GAP;
        let stride = COMMAND_BAR_BUTTON_SIZE + COMMAND_BAR_BUTTON_GAP;
        let reserved = COMMAND_BAR_SEPARATOR_MARGIN * 2 + 1 + COMMAND_BAR_BUTTON_SIZE;
        // 境目のボタンの左端 = 直前のボタンの右端 + 余白 + 罫線 + 余白。
        let break_left = start + stride * brk as i32 - COMMAND_BAR_BUTTON_GAP
            + COMMAND_BAR_SEPARATOR_MARGIN * 2
            + 1;
        let width = break_left + COMMAND_BAR_BUTTON_SIZE + reserved - 1;

        let mut tb = make_toolbar(96);
        layout(&mut tb, width, 36);

        assert_eq!(tb.state.primary_shown, brk, "境目のボタンは落ちる");
        assert_eq!(
            tb.state.separators.len(),
            1,
            "残るのは「…」の手前の 1 本だけ"
        );

        // 1px 広ければ境目のボタンと罫線がそろって出る。
        let mut tb = make_toolbar(96);
        layout(&mut tb, width + 1, 36);
        assert_eq!(tb.state.primary_shown, brk + 1);
        assert_eq!(tb.state.separators.len(), 2);
    }

    #[test]
    fn icon_is_centered_in_the_button() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        let l = tb.state.layouts[0];
        assert_eq!(l.icon_rect.right - l.icon_rect.left, COMMAND_BAR_ICON_SIZE);
        assert_eq!(
            l.icon_rect.left - l.rect.left,
            l.rect.right - l.icon_rect.right,
            "left and right margins must match"
        );
        assert_eq!(
            l.icon_rect.top - l.rect.top,
            l.rect.bottom - l.icon_rect.bottom,
            "top and bottom margins must match"
        );
    }

    #[test]
    fn buttons_are_vertically_centered_in_the_bar() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        let l = tb.state.layouts[0];
        assert_eq!(l.rect.top, (36 - COMMAND_BAR_BUTTON_SIZE) / 2);
    }

    #[test]
    fn layout_scales_with_dpi() {
        let mut tb96 = make_toolbar(96);
        layout(&mut tb96, 1600, 36);
        let mut tb192 = make_toolbar(192);
        layout(&mut tb192, 1600, 72);

        assert_eq!(tb192.state.layouts.len(), tb96.state.layouts.len());
        assert_eq!(
            tb192.state.layouts[0].rect.left,
            tb96.state.layouts[0].rect.left * 2,
            "200% DPI doubles the offsets"
        );
        assert_eq!(
            tb192.state.layouts[0].rect.right - tb192.state.layouts[0].rect.left,
            (tb96.state.layouts[0].rect.right - tb96.state.layouts[0].rect.left) * 2
        );
    }

    #[test]
    fn narrow_bar_drops_buttons_but_keeps_the_overflow() {
        let mut tb = make_toolbar(96);
        // ドライブコンボ + ボタン 2 個 + 区切り + 「…」がぎりぎり入る程度の幅。
        layout(&mut tb, COMMAND_BAR_DRIVE_WIDTH + 130, 36);

        let count = tb.state.layouts.len();
        assert!(count >= 2, "at least one button and the overflow fit");
        assert!(count < primary_len() + 1, "not everything fits");
        // 「…」は必ず最後に残り、バーの外へはみ出さない。
        assert!(!tb.state.separators.is_empty());
        assert!(tb.state.layouts[count - 1].rect.right <= COMMAND_BAR_DRIVE_WIDTH + 130);
    }

    #[test]
    fn overflow_index_follows_the_buttons_actually_shown() {
        // ボタンを落とした幅でも、「…」の位置は最後に並べた配置と一致していなければ
        // ならない。`buttons.len()` を使うと、落とした分だけ「…」のクリックが
        // 別コマンド（名前の変更）へずれる。
        let mut tb = make_toolbar(96);
        layout(&mut tb, COMMAND_BAR_DRIVE_WIDTH + 130, 36);

        let overflow_index = tb.state.overflow_index();
        assert_eq!(
            overflow_index,
            tb.state.layouts.len() - 1,
            "the overflow is the last laid-out slot"
        );
        assert!(
            overflow_index < primary_len(),
            "this width must actually drop a button, or the test proves nothing"
        );
        // 「…」の配置に対応する実体が overflow であること（主ボタンではない）。
        let button = tb.state.button_at(overflow_index).expect("overflow item");
        assert!(!tb.state.buttons.iter().any(|b| std::ptr::eq(b, button)));
    }

    #[test]
    fn overflow_index_matches_the_last_slot_when_everything_fits() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        assert_eq!(tb.state.overflow_index(), primary_len());
        assert_eq!(tb.state.overflow_index(), tb.state.layouts.len() - 1);
    }

    #[test]
    fn zero_width_lays_out_nothing() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 0, 36);
        assert!(tb.state.layouts.is_empty());
        assert!(tb.state.separators.is_empty());
    }

    #[test]
    fn button_shrinks_to_fit_a_short_bar() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 20);
        let l = tb.state.layouts[0];
        assert_eq!(
            l.rect.bottom - l.rect.top,
            20,
            "button is capped by the bar height"
        );
        assert_eq!(l.rect.top, 0);
    }

    /// `[command_bar]`（#2604）の区切り線が、そのまま帯の群の境目になること。
    /// 区切り位置を既定の定数から取っていると、構成を変えても罫線が 3 番目の手前に残る。
    #[test]
    fn configured_separators_become_group_breaks() {
        use CommandBarEntry::{Command, Separator};
        let cfg = CommandBarLayout {
            primary: vec![
                Command(crate::presentation::components::menu::IDM_EDIT_COPY),
                Separator,
                Command(crate::presentation::components::menu::IDM_EDIT_MOVE),
                Command(crate::presentation::components::menu::IDM_EDIT_RENAME),
                Separator,
                Command(crate::presentation::components::menu::IDM_EDIT_DELETE),
            ],
            overflow: vec![],
        };
        let mut tb = make_toolbar_with(96, cfg);
        layout(&mut tb, 800, 36);

        assert_eq!(tb.state.buttons.len(), 4);
        assert_eq!(tb.state.layouts.len(), 4 + 1);
        // 群の境目 2 本 + 「…」の手前の 1 本。
        assert_eq!(tb.state.separators.len(), 3);
        for (n, brk) in [1usize, 3].into_iter().enumerate() {
            let sep = tb.state.separators[n];
            assert!(sep.left >= tb.state.layouts[brk - 1].rect.right);
            assert!(sep.right <= tb.state.layouts[brk].rect.left);
        }
    }

    /// 主ボタンを 1 個も置かない構成でも「…」だけは並ぶこと。
    #[test]
    fn empty_primary_still_lays_out_the_overflow() {
        let cfg = CommandBarLayout {
            primary: vec![],
            overflow: commands::default_layout().overflow,
        };
        let mut tb = make_toolbar_with(96, cfg);
        layout(&mut tb, 800, 36);
        // 「主ボタンが 1 個も入らない幅なら「…」も置かない」規則を、空の構成へ当てはめない。
        assert_eq!(tb.state.layouts.len(), 1, "「…」だけ");
        assert_eq!(tb.state.overflow_index(), 0);
        assert!(
            tb.state.separators.is_empty(),
            "左に群が無いので罫線は引かない"
        );
        assert_eq!(
            tb.state.layouts[0].rect.left,
            COMMAND_BAR_DRIVE_WIDTH + COMMAND_BAR_BUTTON_GAP
        );
    }

    /// 構成の差し替えで、古い並びの添字に付いた押下・フォーカス・配置を持ち越さないこと。
    /// 持ち越すと、押したまま差し替わったボタンが離した瞬間に別のコマンドとして発火する。
    #[test]
    fn replacing_buttons_drops_index_based_state() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        tb.state.pressed = Some(2);
        tb.state.focused = Some(4);

        let (buttons, breaks) = buttons_for(
            &CommandBarLayout {
                primary: vec![CommandBarEntry::Command(
                    crate::presentation::components::menu::IDM_EDIT_COPY,
                )],
                overflow: vec![],
            },
            &CommandContext::default(),
        );
        let old = tb.state.replace_buttons(buttons, breaks);

        assert_eq!(old.len(), primary_len(), "外した古いボタンが返る");
        assert_eq!(tb.state.pressed, None);
        assert_eq!(tb.state.focused, None);
        assert!(tb.state.layouts.is_empty());
        assert!(tb.state.group_breaks.is_empty());
        assert_eq!(tb.state.buttons.len(), 1);
    }

    /// 「…」に載せるコマンドが無い構成では「…」を押せないこと（区切り線だけでも同じ）。
    /// 押せるままだと、空のメニューが即座に閉じて何も起きない。
    #[test]
    fn overflow_is_disabled_when_nothing_would_be_listed() {
        let with = |overflow| CommandBarLayout {
            primary: vec![],
            overflow,
        };
        assert!(!overflow_enabled(&with(vec![])));
        assert!(!overflow_enabled(&with(vec![CommandBarEntry::Separator])));
        assert!(overflow_enabled(&commands::default_layout()));
    }

    /// ツールチップの文言は実際のボタン列から引くこと（宣言順の定数ではない）。
    #[test]
    fn tooltip_text_follows_the_configured_buttons() {
        crate::tests::i18n::init_i18n();
        let tb = make_toolbar_with(
            96,
            CommandBarLayout {
                primary: vec![CommandBarEntry::Command(
                    crate::presentation::components::menu::IDM_EDIT_DELETE,
                )],
                overflow: vec![],
            },
        );
        let name = commands::label(crate::presentation::components::menu::IDM_EDIT_DELETE);
        assert!(!name.is_empty());
        assert!(tooltip_text(&tb.state.buttons, 0).starts_with(&name));
        assert_eq!(
            tooltip_text(&tb.state.buttons, 1),
            crate::fl!("cmd-overflow")
        );
        assert_eq!(tooltip_text(&tb.state.buttons, 2), "");
    }
}
