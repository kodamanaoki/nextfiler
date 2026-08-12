//! ホームビュー（#681）のウィンドウ状態。
//!
//! DriveBar（#832）と同じく、公開メソッドはすべて `&self` のため、ウィンドウプロシージャと
//! 共有する可変状態は `Cell` / `RefCell` の内部可変で持つ。単一の UI スレッド上でのみ触る。

use super::layout::{HomeLayout, HomeMetrics};
use crate::application::home_model::HomeModel;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::HomeColors;
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};

/// ビューが表示する中身（モデル＋カードごとのアイコン索引）。
///
/// アイコン索引（システムイメージリストの `iIcon`）を**モデルと同時に**受け取るのは、解決に
/// `SHGetFileInfoW` が要り、切断ドライブやネットワーク上のピンでは長時間ブロックしうるため。
/// モデル構築と一緒に背景スレッドで済ませ、UI スレッドは描くだけにする（#1198 の教訓）。
#[derive(Debug, Clone, Default)]
pub struct HomeContent {
    /// 一度でも収集が終わったか。**既定は `false`**（＝まだ何も読んでいない）。
    ///
    /// 「まだ読んでいない」と「読んだ結果カードが 1 枚も無い」を区別するために持つ。区別が
    /// 無いと、収集中（実測: NAS を含む構成で 5 秒前後）ずっと「表示できる項目がありません」と
    /// 出てしまい、直後にカードが現れる。収集は
    /// [`collect_content`](crate::presentation::windows::window_state::home_controller) が
    /// 必ず `true` にして返す。
    pub loaded: bool,
    pub model: HomeModel,
    /// カードの**通し番号**（[`layout`](super::layout) と同じフラット順）に対応するアイコン索引。
    /// モデルのカード数と長さが揃わない場合、足りないぶんは既定アイコンで描く。
    pub icons: Vec<i32>,
}

/// ウィンドウプロシージャが `GWLP_USERDATA` 経由で触る可変状態。
pub(crate) struct HomeViewState {
    /// 表示中の中身。
    pub(crate) content: RefCell<HomeContent>,
    /// 現在のクライアント寸法で計算済みの配置。`content` / クライアント幅 / DPI が変わったときに
    /// 作り直す（スクロールでは作り直さない）。
    pub(crate) layout: RefCell<HomeLayout>,
    /// スケール後のレイアウト寸法。DPI 変更で作り直す。
    pub(crate) metrics: Cell<HomeMetrics>,
    /// 縦スクロール量（px, 0 以上）。
    pub(crate) scroll_offset: Cell<i32>,
    pub(crate) client_width: Cell<i32>,
    pub(crate) client_height: Cell<i32>,
    pub(crate) dpi: Cell<u32>,
    pub(crate) colors: Cell<HomeColors>,
    /// 非アクティブペインの減光量（#1429）。中身を描いたあとに地色をこの不透明度で被せる。
    /// **0 は減光しない**（既定・ハイコントラスト・アクティブペイン）。値は
    /// [`PaneManager`](crate::presentation::windows::window_state::PaneManager) が配る。
    pub(crate) inactive_dim: Cell<u8>,
    /// hover 中のカードの通し番号と、そこへ出入りするフェード（#682）。
    ///
    /// 読み書きは [`set_hover`](Self::set_hover) / [`hover_alpha`](Self::hover_alpha) を通す
    /// （`Cell` は中身を取り出して書き戻す必要があり、素で触ると更新を落としやすい）。
    pub(crate) hover: Cell<WindowHoverFade<usize>>,
    /// キーボードフォーカス中のカードの通し番号。ビュー自体がフォーカスを持つかは
    /// [`focused`](Self::focused) が別に持つ（フォーカス枠を出すかの判断に要る）。
    pub(crate) focused_card: Cell<Option<usize>>,
    /// このビューがキーボードフォーカスを持っているか。
    pub(crate) focused: Cell<bool>,
    /// `TrackMouseEvent(TME_LEAVE)` を購読済みか。
    pub(crate) tracking_mouse: Cell<bool>,
    /// 活性化されたが親がまだ引き取っていないカードの通し番号。
    ///
    /// ウィンドウプロシージャは `&HomeViewState` しか持てないため、`HVN_ITEM_ACTIVATED` を
    /// 送る前にここへ置き、親が [`HomeView::take_activated_target`](super::HomeView::take_activated_target)
    /// で引き取る（`ItemListView` の `take_pending_*` と同じ受け渡し）。
    pub(crate) pending_activation: Cell<Option<usize>>,
    /// セクション見出し・カード見出し（`BodyStrong`）のフォント。
    pub(crate) header_font: Cell<HFONT>,
    /// 副題（`Caption`）のフォント。
    pub(crate) sub_font: Cell<HFONT>,
}

impl HomeViewState {
    /// hover 対象を移す（#682）。再描画とコマ送りタイマーは [`WindowHoverFade`] が面倒を見る。
    pub(crate) fn set_hover(&self, window: HWND, card: Option<usize>) {
        let mut fade = self.hover.get();
        fade.set_target(window, card, self.colors.get().high_contrast);
        self.hover.set(fade);
    }

    /// フェードを 1 コマ進める（#682）。
    pub(crate) fn tick_hover(&self, window: HWND) {
        let mut fade = self.hover.get();
        fade.tick(window);
        self.hover.set(fade);
    }

    /// カード `index` に載っている hover の濃さ（0..=1, #682）。
    pub(crate) fn hover_alpha(&self, index: usize) -> f32 {
        self.hover.get().alpha(index)
    }

    /// フェードのタイマーを落とす（`Drop`, #682）。
    pub(crate) fn stop_hover(&self, window: HWND) {
        let mut fade = self.hover.get();
        fade.stop(window);
        self.hover.set(fade);
    }

    pub(crate) fn new() -> Self {
        Self {
            content: RefCell::new(HomeContent::default()),
            layout: RefCell::new(HomeLayout::default()),
            metrics: Cell::new(HomeMetrics::scaled(|v| v)),
            scroll_offset: Cell::new(0),
            client_width: Cell::new(0),
            client_height: Cell::new(0),
            dpi: Cell::new(96),
            colors: Cell::new(HomeColors::default()),
            inactive_dim: Cell::new(0),
            hover: Cell::new(WindowHoverFade::new(super::HOVER_FADE_TIMER_ID)),
            focused_card: Cell::new(None),
            focused: Cell::new(false),
            tracking_mouse: Cell::new(false),
            pending_activation: Cell::new(None),
            header_font: Cell::new(HFONT(std::ptr::null_mut())),
            sub_font: Cell::new(HFONT(std::ptr::null_mut())),
        }
    }

    /// カードの総数。
    pub(crate) fn card_count(&self) -> usize {
        self.content.borrow().model.card_count()
    }

    /// スクロールできる最大量（px）。中身が収まりきるなら 0。
    pub(crate) fn max_scroll(&self) -> i32 {
        (self.layout.borrow().content_height - self.client_height.get()).max(0)
    }

    /// スクロール量を有効範囲へ丸めて設定する。値が動いたら `true`。
    pub(crate) fn set_scroll(&self, offset: i32) -> bool {
        let clamped = offset.clamp(0, self.max_scroll());
        let changed = clamped != self.scroll_offset.get();
        self.scroll_offset.set(clamped);
        changed
    }

    /// 現在のクライアント幅・DPI で配置を計算し直す。スクロール量は新しい範囲へ丸める。
    pub(crate) fn relayout(&self) {
        let metrics = self.metrics.get();
        let layout = super::layout::layout(
            &self.content.borrow().model,
            &metrics,
            self.client_width.get(),
        );
        *self.layout.borrow_mut() = layout;
        // 中身が縮んで今のスクロール量が範囲外になっているかもしれない。
        let clamped = self.scroll_offset.get().clamp(0, self.max_scroll());
        self.scroll_offset.set(clamped);
        // フォーカス位置がカード数を超えていたら畳む（モデル差し替えで件数が減った場合）。
        if let Some(index) = self.focused_card.get()
            && index >= self.card_count()
        {
            self.focused_card.set(None);
        }
        // hover はマウス位置から毎回引き直されるが、配置が変わった時点で無効になる。
        // フェード（#682）も捨てる（キーが通し番号なので、残すと別のカードが光りながら消える）。
        let mut fade = self.hover.get();
        fade.clear();
        self.hover.set(fade);
    }

    /// フォントを差し替える。**古いフォントは必ず破棄する**（テーマ・DPI 変更のたびに
    /// `CreateFontIndirectW` するため、捨てないと GDI ハンドルが積み上がる）。
    pub(crate) fn set_fonts(&self, header: HFONT, sub: HFONT) {
        for (slot, next) in [(&self.header_font, header), (&self.sub_font, sub)] {
            let old = slot.replace(next);
            if !old.is_invalid() {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
    }

    /// 保持している GDI オブジェクトを解放する（`WM_DESTROY`）。
    pub(crate) fn release_fonts(&self) {
        for slot in [&self.header_font, &self.sub_font] {
            let old = slot.replace(HFONT(std::ptr::null_mut()));
            if !old.is_invalid() {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
    }
}
