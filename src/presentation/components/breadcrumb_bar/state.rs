use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::breadcrumb::BreadcrumbSegment;
use crate::presentation::theme::BreadcrumbColors;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::HFONT;

/// クリック位置が帯のどこに当たったか。
///
/// シェブロンと真の空白を区別する。両者を混ぜると、シェブロン上のクリックが空白扱いになり
/// 編集モードへ入ってしまう（編集の入口は「空白部クリック」で、シェブロンのフライアウトは
/// #825 の範囲）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HitZone {
    /// セグメントのラベル/バックプレート上。値は `segments` の絶対インデックス。
    Segment(usize),
    /// セグメント間のシェブロン上。現時点では何もしない（#825 でフライアウトを出す）。
    Chevron,
    /// どのセグメントにもシェブロンにも当たらない空白。
    Blank,
}

/// 画面に置かれたセグメント 1 つ分の矩形。
///
/// 幅が足りないときは先頭側のセグメントが省略されるため、`segments` と 1:1 では
/// **ない**。どのセグメントを指すかは [`SegmentLayout::index`] が持つ。
pub(crate) struct SegmentLayout {
    /// [`BreadcrumbState::segments`] における絶対インデックス。
    pub index: usize,
    /// クリック判定と hover バックプレートの矩形。
    pub segment_rect: RECT,
    /// ラベル描画矩形（左右パディングを除いた内側）。
    pub text_rect: RECT,
    /// 直後のシェブロン矩形。末尾セグメントの後ろには置かないため `None`。
    pub chevron_rect: Option<RECT>,
}

pub(crate) struct BreadcrumbState {
    /// 最上位の祖先が先頭・カレントが末尾。
    pub segments: Vec<BreadcrumbSegment>,
    pub layouts: Vec<SegmentLayout>,
    /// 幅不足で先頭側を省略したか（省略記号を描く）。
    pub overflowed: bool,
    /// hover 中のセグメント（バックプレートを描く対象）。シェブロン/空白上では `None`。
    pub hovered: Option<usize>,
    /// 押下が始まった位置。`None` はボタンが押されていない状態で、
    /// `Some(HitZone::Blank)`（空白で押した）とは区別する。
    pub pressed: Option<HitZone>,
    pub font: HFONT,
    pub dpi: u32,
    pub colors: BreadcrumbColors,
    pub tracking_mouse: bool,
    /// 直近のクライアント幅。レイアウト計算に使う。
    pub client_width: i32,
    /// ヘッダー帯へ Mica を延長できているか（#822）。true のとき背景を塗らずグラスを残し、
    /// テキストをアルファ付き（`DrawThemeTextEx`）で描く。false（非対応 OS）では従来どおり
    /// 不透明背景＋通常テキスト。
    pub mica_active: bool,
    /// 最後に支援技術へ WinEvent を送ったときの状態（#1222）。
    /// [`accessible::notify_changes`](super::accessible::notify_changes) だけが読み書きする。
    pub last_a11y: BarSignature,
}

impl BreadcrumbState {
    pub fn new() -> Self {
        Self {
            segments: Vec::new(),
            layouts: Vec::new(),
            overflowed: false,
            hovered: None,
            pressed: None,
            font: HFONT::default(),
            dpi: 96,
            colors: BreadcrumbColors::default(),
            tracking_mouse: false,
            client_width: 0,
            mica_active: false,
            last_a11y: BarSignature::default(),
        }
    }
}
