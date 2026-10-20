use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::components::specs::FolderBarItem;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::CommandBarColors;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// 帯のどこに当たったか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum HitZone {
    /// 登録フォルダーのボタン。値は**登録の index**（[`FolderBarState::items`] の添字）で、
    /// 配置の添字ではない（幅不足で末尾が「»」へ回ると両者はずれない——先頭から並べるので
    /// 一致する——が、意味の上で区別しておく）。
    Button(usize),
    /// 入りきらなかった登録フォルダーを出す「»」。
    Chevron,
}

/// 画面に置いたボタン 1 個ぶんの矩形。
pub(crate) struct ButtonLayout {
    /// [`FolderBarState::items`] の添字。
    pub index: usize,
    /// ヒットテストとバックプレートの矩形（バーのクライアント座標）。
    pub rect: RECT,
    /// フォルダーのグリフ。
    pub icon_rect: RECT,
    /// ラベル。
    pub text_rect: RECT,
}

/// 文字とグリフの色。コマンドバーの配色（バックプレート・枠）に足りない分だけを持つ。
#[derive(Clone, Copy)]
pub(crate) struct FolderBarColors {
    pub bar: CommandBarColors,
    /// ラベルの色。
    pub text: COLORREF,
    /// 0 件のときのヒント文の色（ラベルより一段弱い）。
    pub hint: COLORREF,
}

impl Default for FolderBarColors {
    fn default() -> Self {
        Self {
            bar: CommandBarColors::default(),
            text: COLORREF(0),
            hint: COLORREF(0x0080_8080),
        }
    }
}

pub(crate) struct FolderBarState {
    /// 並べる登録フォルダー（登録順）。
    pub items: Vec<FolderBarItem>,
    /// `items` を作ったときの登録フォルダーの世代（#1431）。まだ一度も受け取っていなければ `None`。
    pub generation: Option<u64>,
    /// 実際に並べたボタン（先頭から `shown` 個）。
    pub layouts: Vec<ButtonLayout>,
    /// 入りきらなかったときの「»」の矩形。全部入っていれば `None`。
    pub chevron_rect: Option<RECT>,
    /// 0 件のときのヒント文の矩形。
    pub hint_rect: Option<RECT>,
    /// hover 中の位置と、そこへ出入りするフェード（#682）。
    pub hover: WindowHoverFade<HitZone>,
    /// 左ボタンの押下位置。
    pub pressed: Option<HitZone>,
    /// 中ボタンの押下位置（新しいタブで開く）。左とは別に持つ。
    pub middle_pressed: Option<HitZone>,
    /// 右ボタンの押下位置（コンテキストメニュー）。左とは別に持つ（#1714 と同じ理由）。
    pub right_pressed: Option<HitZone>,
    /// キーボードフォーカスのある項目。
    pub focused: Option<HitZone>,
    /// ファイルのドラッグが指しているボタン（登録の index）。
    pub drag_hover: Option<usize>,
    pub font: HFONT,
    pub dpi: u32,
    pub colors: FolderBarColors,
    /// フォルダーのグリフ（現在の色・DPI で焼いたもの）。
    pub folder_icon: Option<HICON>,
    pub tracking_mouse: bool,
    pub client_width: i32,
    pub client_height: i32,
    /// ヘッダー帯へ Mica を延長できているか（#822）。
    pub mica_active: bool,
    /// 最後に支援技術へ WinEvent を送ったときの状態（#1222）。
    pub last_a11y: BarSignature,
}

impl FolderBarState {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            generation: None,
            layouts: Vec::new(),
            chevron_rect: None,
            hint_rect: None,
            hover: WindowHoverFade::new(super::HOVER_FADE_TIMER_ID),
            pressed: None,
            middle_pressed: None,
            right_pressed: None,
            focused: None,
            drag_hover: None,
            font: HFONT::default(),
            dpi: 96,
            colors: FolderBarColors::default(),
            folder_icon: None,
            tracking_mouse: false,
            client_width: 0,
            client_height: 0,
            mica_active: false,
            last_a11y: BarSignature::default(),
        }
    }

    /// 並べたボタンのうち、登録 `index` のもの。
    pub fn layout_of(&self, index: usize) -> Option<&ButtonLayout> {
        self.layouts.iter().find(|l| l.index == index)
    }

    /// 並べた項目の並び（キーボード移動の順）。ボタン群のあとに「»」。
    pub fn focus_order(&self) -> Vec<HitZone> {
        let mut order: Vec<HitZone> = self
            .layouts
            .iter()
            .map(|l| HitZone::Button(l.index))
            .collect();
        if self.chevron_rect.is_some() {
            order.push(HitZone::Chevron);
        }
        order
    }

    /// 入りきらず「»」に回った登録の index（登録順）。
    pub fn hidden_indices(&self) -> Vec<usize> {
        (0..self.items.len())
            .filter(|&i| self.layout_of(i).is_none())
            .collect()
    }
}
