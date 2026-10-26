//! コマンドバー（#677）のウィンドウ状態。

use super::commands::CommandContext;
use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::CommandBarColors;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// 帯に置かれる 1 個のボタンの実体。
pub(crate) struct ButtonItem {
    /// `menu::IDM_*`。クリックで `WM_COMMAND(id)` として送る。
    pub(crate) id: usize,
    /// 実行可能か。false ならグレーアウトし、クリックを無視する。
    pub(crate) enabled: bool,
    /// 現在のテーマ色・DPI で描いたグリフ（有効時）。
    pub(crate) icon: Option<HICON>,
    /// 同上（無効時）。有効・無効で色が違うため 2 枚持つ。
    pub(crate) icon_disabled: Option<HICON>,
}

/// ボタン 1 個の配置。すべてバーのクライアント座標。
///
/// `RECT` が `Eq` を実装しないため `PartialEq` のみ導出する。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ButtonLayout {
    /// バックプレートとヒットテストの矩形。
    pub(crate) rect: RECT,
    /// グリフを描くキャンバス矩形（`rect` の中央）。
    pub(crate) icon_rect: RECT,
}

/// ウィンドウプロシージャが `GWLP_USERDATA` 経由で触る可変状態。
pub(crate) struct CommandBarState {
    /// 主ボタン（実効構成 `CommandBarLayout::primary` のコマンドを同順に、#2604）。
    pub(crate) buttons: Vec<ButtonItem>,
    /// `buttons` のうち、**直前に区切り線を入れる**位置（[`split_primary`](super::commands::split_primary)
    /// が実効構成の区切り線から作る）。性質の違う群の境目を分ける（#1038）。
    pub(crate) group_breaks: Vec<usize>,
    /// 「…」オーバーフローボタン。常に 1 個。載せるコマンドが無い構成（#2604）でだけ無効。
    pub(crate) overflow: ButtonItem,
    /// 実際に帯へ並べた配置。先頭から `primary_shown` 個が `buttons` に対応し、その次
    /// （＝末尾）が `overflow` の配置。幅が足りないときは `primary_shown < buttons.len()` になる。
    pub(crate) layouts: Vec<ButtonLayout>,
    /// `layouts` の先頭のうち、`buttons` へ対応づく個数。`overflow` の位置でもある。
    pub(crate) primary_shown: usize,
    /// 区切り線。群の境目（`group_breaks`、#1038）と「主ボタン群と「…」の間」の 1 本を
    /// 左から順に持つ。幅が足りず 1 個も
    /// 並べられないときは空。
    pub(crate) separators: Vec<RECT>,
    /// hover 中のボタン（`layouts` のインデックス）と、そこへ出入りするフェード（#682）。
    pub(crate) hover: WindowHoverFade<usize>,
    /// 押下中のボタン（`layouts` のインデックス）。
    pub(crate) pressed: Option<usize>,
    /// キーボードフォーカス中のボタン（`layouts` のインデックス）。フォーカスが無いバーでは `None`。
    pub(crate) focused: Option<usize>,
    /// `TrackMouseEvent(TME_LEAVE)` を購読済みか。`WM_MOUSELEAVE` 受信で解除される。
    pub(crate) tracking_mouse: bool,
    /// 最後に反映したコマンド可否の文脈。同じなら再描画しない。
    pub(crate) context: CommandContext,
    pub(crate) colors: CommandBarColors,
    pub(crate) dpi: u32,
    /// ヘッダー帯へ Mica を延長できているか（#822）。true のとき帯背景を塗らずグラスを残し、
    /// アイコン・バックプレートをアルファ付きで描く。false（非対応 OS）では従来どおり不透明。
    pub(crate) mica_active: bool,
    /// 最後に支援技術へ WinEvent を送ったときの状態（#1222）。
    /// [`accessible::notify_changes`](super::accessible::notify_changes) だけが読み書きする。
    pub(crate) last_a11y: BarSignature,
}

impl CommandBarState {
    /// `layouts` のうち「…」ボタンのインデックス。
    ///
    /// **並べた個数**（`primary_shown`）であって `buttons.len()` ではない。幅が足りず主ボタンを
    /// 落としたとき、両者はずれる。
    pub(crate) fn overflow_index(&self) -> usize {
        self.primary_shown
    }

    /// `index` のボタン実体を返す。`overflow_index()` なら「…」。
    pub(crate) fn button_at(&self, index: usize) -> Option<&ButtonItem> {
        if index == self.overflow_index() {
            Some(&self.overflow)
        } else {
            self.buttons.get(index)
        }
    }

    /// 有効なボタンだけを対象にしたヒットテスト。無効ボタンは hover も押下もしない。
    pub(crate) fn enabled_at(&self, index: usize) -> bool {
        self.button_at(index).is_some_and(|b| b.enabled)
    }

    /// 主ボタンを差し替え（#2604 の構成変更）、外した古いボタンを返す（アイコンの破棄は呼び出し側）。
    ///
    /// 押下とフォーカスは**配置の添字**で持っているので、並びが変わると同じ添字が別のボタンを
    /// 指す。押したままのボタンが別コマンドとして `WM_LBUTTONUP` で発火しないよう捨てる。
    /// 配置（`layouts`）も古い並びのものなので空にし、次の `recompute_layout` まで何も当たらない
    /// ようにする。hover はウィンドウのタイマーを握るので呼び出し側で止める。
    pub(crate) fn replace_buttons(
        &mut self,
        buttons: Vec<ButtonItem>,
        group_breaks: Vec<usize>,
    ) -> Vec<ButtonItem> {
        self.pressed = None;
        self.focused = None;
        self.layouts.clear();
        self.separators.clear();
        self.primary_shown = 0;
        self.group_breaks = group_breaks;
        std::mem::replace(&mut self.buttons, buttons)
    }
}
