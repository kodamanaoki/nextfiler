//! DriveBar（#832）のウィンドウ状態。
//!
//! トレイト [`DriveBarOperation`](crate::presentation::components::specs::DriveBarOperation) の
//! メソッドはすべて `&self` のため、ウィンドウプロシージャと共有する可変状態は `Cell` /
//! `RefCell` の内部可変で持つ。単一の UI スレッド上でのみ触り、描画（`WM_PAINT`）と
//! 状態更新（`add_drive` 等）が入れ子にならないため借用が競合することはない。

use super::capacity::{CapacityCache, new_cache};
use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::tooltip::Tooltip;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::DriveBarColors;
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

/// ウィンドウプロシージャが `GWLP_USERDATA` 経由で触る可変状態。
pub(crate) struct DriveBarState {
    /// 表示するドライブ文字列。`add_drive` / `clear_drives` で更新する。値は供給元
    /// `FileSystem::list_drives()` の返り値そのままで、ローカルでは **`"C:\"` 形式**
    /// （末尾区切り付き）。照合時はこの末尾区切りを落として比較する（#972）。
    pub(crate) drives: RefCell<Vec<String>>,
    /// 選択中のインデックス。`set_cur_sel` / `select_drive_from_path` で更新する。
    /// これらは表示同期のみで、親へ `CBN_SELCHANGE` を送らない（`CB_SETCURSEL` と同じ意味論）。
    pub(crate) selected: Cell<Option<usize>>,
    /// フィールドの hover と、そこへ出入りするフェード（#682）。
    ///
    /// この島の hover 対象は 1 つだけなのでキーは `()`。読み書きは
    /// [`set_hover`](Self::set_hover) / [`hover_alpha`](Self::hover_alpha) を通す
    /// （`Cell` は中身を取り出して書き戻す必要があり、素で触ると更新を落としやすい）。
    pub(crate) hover: Cell<WindowHoverFade<()>>,
    /// キーボードフォーカス中か。
    pub(crate) focused: Cell<bool>,
    /// `TrackMouseEvent(TME_LEAVE)` を購読済みか。`WM_MOUSELEAVE` 受信で解除される。
    pub(crate) tracking_mouse: Cell<bool>,
    /// 現在の配色。テーマ切替で `Toolbar` から差し替わる。
    pub(crate) colors: Cell<DriveBarColors>,
    /// ドロップダウンを自前ポップアップ（#853）で描くためのテーマ。テーマ適用前
    /// （`apply_theme` を一度も通っていない起動直後）は `None` で、そのときだけ標準メニューで出る。
    pub(crate) menu_style: Cell<Option<MenuPopupStyle>>,
    pub(crate) dpi: Cell<u32>,
    /// ヘッダー帯へ Mica を延長できているか（#822）。true のとき島の外周を塗らずグラスを残し、
    /// 島とテキストをアルファ付きで描く。false（非対応 OS）では従来どおり不透明。
    pub(crate) mica_active: Cell<bool>,
    /// ドライブ名の描画フォント（本文 UI フォント）。
    pub(crate) font: Cell<HFONT>,
    /// 島に紐づく空き容量ツールチップ（#881）。ツールは 1 個（島のクライアント矩形）。
    /// 生成失敗時は `None` で、そのとき容量ツールチップだけが出なくなる。
    /// 文字列の更新（`&mut Tooltip` が要る）を `&self` のトレイトメソッド・`wnd_proc` から
    /// 行うため `RefCell` に置く。
    pub(crate) tooltip: RefCell<Option<Tooltip>>,
    /// ドライブごとの空き容量キャッシュ（#881）。背景スレッドが書き、UI スレッドが読む。
    /// 遅いドライブの問い合わせで UI を塞がないための土台（`capacity` モジュール参照）。
    pub(crate) capacities: CapacityCache,
    /// 最後に支援技術へ WinEvent を送ったときの状態（#1222）。
    /// [`accessible::notify_changes`](super::accessible::notify_changes) だけが読み書きする。
    pub(crate) last_a11y: Cell<BarSignature>,
}

impl DriveBarState {
    pub(crate) fn new() -> Self {
        Self {
            drives: RefCell::new(Vec::new()),
            selected: Cell::new(None),
            hover: Cell::new(WindowHoverFade::new(super::HOVER_FADE_TIMER_ID)),
            focused: Cell::new(false),
            tracking_mouse: Cell::new(false),
            colors: Cell::new(DriveBarColors::default()),
            menu_style: Cell::new(None),
            dpi: Cell::new(96),
            mica_active: Cell::new(false),
            font: Cell::new(HFONT(std::ptr::null_mut())),
            tooltip: RefCell::new(None),
            capacities: new_cache(),
            last_a11y: Cell::new(BarSignature::default()),
        }
    }

    /// 選択中のドライブ文字列。未選択なら `None`。
    pub(crate) fn selected_drive(&self) -> Option<String> {
        let idx = self.selected.get()?;
        self.drives.borrow().get(idx).cloned()
    }

    /// hover を切り替える（#682）。状態が変わったら `true`。再描画とコマ送りタイマーは
    /// [`WindowHoverFade`] が面倒を見る。
    pub(crate) fn set_hover(&self, window: HWND, hovered: bool) -> bool {
        let mut fade = self.hover.get();
        let changed = fade.set_target(
            window,
            hovered.then_some(()),
            self.colors.get().high_contrast,
        );
        self.hover.set(fade);
        changed
    }

    /// フェードを 1 コマ進める（#682）。
    pub(crate) fn tick_hover(&self, window: HWND) {
        let mut fade = self.hover.get();
        fade.tick(window);
        self.hover.set(fade);
    }

    /// 現在の hover の濃さ（0..=1, #682）。
    pub(crate) fn hover_alpha(&self) -> f32 {
        self.hover.get().alpha(())
    }

    /// フェードのタイマーを落とす（`Drop`, #682）。
    pub(crate) fn stop_hover(&self, window: HWND) {
        let mut fade = self.hover.get();
        fade.stop(window);
        self.hover.set(fade);
    }
}
