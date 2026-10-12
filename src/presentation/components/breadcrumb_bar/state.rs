use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::breadcrumb::BreadcrumbSegment;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::BreadcrumbColors;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::HFONT;

/// クリック位置が帯のどこに当たったか。
///
/// シェブロンと真の空白を区別する。両者を混ぜると、シェブロン上のクリックが空白扱いになり
/// 編集モードへ入ってしまう（編集の入口は「空白部クリック」、シェブロンはフライアウト）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HitZone {
    /// セグメントのラベル/バックプレート上。値は `segments` の絶対インデックス。
    Segment(usize),
    /// セグメント直後のシェブロン上。値は**そのシェブロンが子を出すセグメント**の絶対
    /// インデックス（#825）。末尾セグメントのシェブロンはカレント配下の子を出す。
    Chevron(usize),
    /// 幅不足で省略した祖先を示す「…」の上（#825）。省略された祖先へ直接移動できる。
    Overflow,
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
    /// 直後のシェブロン矩形。**末尾セグメントにも置く**（カレント配下の子を出す, #825）。
    /// 帯の右端で幅が残らず潰れた場合だけ `None`（描画もヒットテストもしない）。
    pub chevron_rect: Option<RECT>,
}

pub(crate) struct BreadcrumbState {
    /// 最上位の祖先が先頭・カレントが末尾。
    pub segments: Vec<BreadcrumbSegment>,
    pub layouts: Vec<SegmentLayout>,
    /// 幅不足で先頭側を省略したときの「…」の矩形。省略していなければ `None`。
    /// クリックで省略された祖先のフライアウトを出す（#825）。
    pub overflow_rect: Option<RECT>,
    /// hover 中の位置（バックプレートを描く対象）と、そこへ出入りするフェード（#682）。
    /// 空白上では `None`。
    pub hover: WindowHoverFade<HitZone>,
    /// 帯全体への hover（#2609）。入力欄の島の面を変えるフェード。位置に依らず、カーソルが
    /// 帯の上にあるあいだ `Some(())`。セグメントの [`Self::hover`] とはタイマーを分ける。
    pub field_hover: WindowHoverFade<()>,
    /// 子一覧の取得を待っているシェブロン（#825）。値はセグメントの絶対インデックス。
    /// 押下状態のまま描いて「読み込み中」を示す（UI スレッドは止めない）。
    pub pending_chevron: Option<usize>,
    /// 押下が始まった位置。`None` はボタンが押されていない状態で、
    /// `Some(HitZone::Blank)`（空白で押した）とは区別する。
    pub pressed: Option<HitZone>,
    /// 右ボタンの押下が始まった位置（#1714）。左の [`Self::pressed`] とは**別に持つ**。
    /// 1 つに混ぜると、左で押して右で離した（またはその逆）ときに押下と離上のゾーンが
    /// 一致してしまい、押していないボタンの動作が走る。
    pub right_pressed: Option<HitZone>,
    pub font: HFONT,
    pub dpi: u32,
    pub colors: BreadcrumbColors,
    pub tracking_mouse: bool,
    /// 直近のクライアント幅。レイアウト計算に使う。
    pub client_width: i32,
    /// 直近のレイアウト計算で使った帯の高さ（#2609）。セグメントの矩形は島の枠の内側へ縦に
    /// 縮めてあるため、クリック判定の縦はこちら（帯全体）で見る。
    pub client_height: i32,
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
            overflow_rect: None,
            hover: WindowHoverFade::new(super::HOVER_FADE_TIMER_ID),
            field_hover: WindowHoverFade::new(super::FIELD_HOVER_FADE_TIMER_ID),
            pending_chevron: None,
            pressed: None,
            right_pressed: None,
            font: HFONT::default(),
            dpi: 96,
            colors: BreadcrumbColors::default(),
            tracking_mouse: false,
            client_width: 0,
            client_height: 0,
            mica_active: false,
            last_a11y: BarSignature::default(),
        }
    }
}
