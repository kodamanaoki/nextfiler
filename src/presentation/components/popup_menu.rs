//! Windows 11 スタイルの自前ポップアップメニュー（#853 / #678 Phase 2）。
//!
//! [`MenuBuilder`](super::menu_builder::MenuBuilder) の `show_popup` が `TrackPopupMenu` の
//! 代わりに使う描画・操作系。標準メニューでは OS が持っていた見た目（角丸 8px・Acrylic・
//! 広い余白・角丸ホバー）と操作（↑↓/Enter/Esc/アクセラレータ・サブメニュー・スクロール）を
//! 自前で持ち直す。
//!
//! # 責務の分かれ方
//!
//! | モジュール | 持つもの |
//! | --- | --- |
//! | [`layout`] | 寸法・配置・キーボード送り（**HWND も DC も出てこない純粋ロジック**） |
//! | [`window`] | ウィンドウクラス・生成/破棄・`WM_PAINT` などの受け口 |
//! | [`render`] | 1 枚の `WM_PAINT` の中身 |
//! | [`session`] | ポップアップの入れ子と**自前モーダルループ**（入力の交通整理） |
//! | [`accessible`] | 支援技術への公開（`WM_GETOBJECT`） |
//!
//! # シェルのサブメニューだけは標準メニューのまま
//!
//! `IContextMenu::QueryContextMenu`（#797）はシェル拡張のオーナードロー項目と遅延生成の
//! サブメニューを `HMENU` へ直接埋め、その描画は**メニューモーダルループが配る**
//! `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM` に依存している。自前ウィンドウでは
//! これを供給できないため、[`PopupItemKind::OsSubmenu`] だけは `TrackPopupMenu` で開く。
//! Windows 11 自身も「その他のオプションを表示」で従来メニューへ落とすので、見た目の系譜も
//! これで揃う。
//!
//! # ハイコントラスト
//!
//! 角丸も Acrylic も張らず、地・文字・選択はシステム配色（`COLOR_WINDOW` /
//! `COLOR_HIGHLIGHT`）で描く。**アイコンは項目の状態に応じて色を変える**ので、静的な 1 色では
//! 両状態を満たせず #1110 でアイコンごと落とした制約はここで解ける。

pub(crate) mod accessible;
pub(crate) mod layout;
pub(crate) mod render;
pub(crate) mod session;
pub(crate) mod window;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::HMENU;

use crate::presentation::theme::{ColorTokens, Theme};

/// ポップアップの描画に要るテーマ情報。
///
/// [`Theme`] そのものを持ち回さないのは、`MenuBuilder` が `WindowState` を借りずに使われる
/// ところ（ドライブバー #832 など）があるため。`Copy` なので値のまま各所へ渡せる。
#[derive(Clone, Copy)]
pub struct MenuPopupStyle {
    /// 配色トークン（ハイコントラストか否かもここが持つ）。
    pub tokens: ColorTokens,
    /// 描画先の DPI。寸法はすべてここから導出する。
    pub dpi: u32,
    /// 実効テーマがダークか。
    ///
    /// **配色トークンとは別に要る。** `DWMSBT_TRANSIENTWINDOW` の Acrylic を DWM が明暗どちらで
    /// 描くかは `DWMWA_USE_IMMERSIVE_DARK_MODE` で決まり、トークンからは導けない。ここを渡さないと
    /// ダークテーマでも素材だけライトのまま出て、白い文字がほぼ読めなくなる（実機で確認）。
    pub dark: bool,
    /// Acrylic（`DWMSBT_TRANSIENTWINDOW`）を要求してよいか（#1421）。
    ///
    /// メインウィンドウの Mica と**同じ 1 つの判定**（`Theme::backdrop_requested`）から取る。
    /// 半透明のバックドロップを切る理由（描画不具合・低スペック・リモートデスクトップ）は
    /// ウィンドウの種類で変わらないので、Mica だけ切れてメニューは透けたまま、という
    /// 中途半端な状態を作らない。
    pub backdrop: bool,
}

impl MenuPopupStyle {
    /// 現在のテーマからスタイルを取る。
    pub fn from_theme(theme: &Theme) -> Self {
        Self {
            tokens: *theme.colors(),
            dpi: theme.dpi(),
            dark: theme.get_current_mode() == crate::presentation::theme::ThemeMode::Dark,
            backdrop: theme.backdrop_requested(),
        }
    }
}

/// ポップアップ 1 項目の中身。
pub enum PopupItemKind {
    /// コマンドを返す項目。選ばれると `id` が [`track`] の戻り値になる。
    Command {
        /// `MenuBuilder` へ渡されたコマンド id。
        id: usize,
    },
    /// 自前描画のサブメニュー。
    Submenu(Vec<PopupItem>),
    /// 中身を OS（`IContextMenu`）が `HMENU` へ埋めたサブメニュー（#797）。
    /// 開くときだけ `TrackPopupMenu` へ委ねる。
    OsSubmenu(HMENU),
    /// 中身を**開くときに** [`LazySubmenuSource`] から引くサブメニュー（#1359）。
    ///
    /// `key` は供給側が振った識別子で、セッションはその意味を知らない。中身は開くたびに
    /// [`LazySubmenuSource::snapshot`] で引き直し、供給側が「揃った」と知らせてきたら
    /// （[`WM_POPUP_LAZY_READY`](window::WM_POPUP_LAZY_READY)）開いている階層を描き直す。
    LazySubmenu {
        /// 供給側の識別子。
        key: usize,
    },
    /// 区切り線。選択もホバーもしない。
    Separator,
}

/// 遅延サブメニュー（[`PopupItemKind::LazySubmenu`]）の中身を供給する側（#1359）。
///
/// # なぜ「いまの中身」と「取りに行く」を分けるのか
///
/// 中身の取得（フォルダーの列挙など）は遅い FS で数十秒かかりうるので、モーダルループの中で
/// 待てない（UI スレッドの停止, #1087）。セッションは開く時点の中身（取得中なら「読み込み中」
/// を含む仮の姿）をすぐ出し、取得の完了をメッセージで受けて描き直す。
///
/// 供給側はモーダルループの間ずっと借りられるので、内部可変（`RefCell` など）で状態を持つ。
pub trait LazySubmenuSource {
    /// `key` のいまの中身。取得前・取得中・取得後で変わってよい。空なら開かない。
    fn snapshot(&self, key: usize) -> Vec<PopupItem>;

    /// `key` の中身の取得を始める。**冪等であること**（開き直すたびに呼ばれる）。
    ///
    /// 揃ったら `notify` へ [`WM_POPUP_LAZY_READY`](window::WM_POPUP_LAZY_READY)（`wParam` =
    /// `key`）を `PostMessageW` すること。`SendMessageW` は使わない——受け取るのは `notify` の
    /// ウィンドウプロシージャでなく、セッションのモーダルループ（`GetMessageW`）だから。
    fn request(&self, key: usize, notify: HWND);
}

/// ポップアップ 1 項目。
pub struct PopupItem {
    /// 表示文言。
    pub label: String,
    /// 左のアイコン列に描く Fluent グリフ（#672）。`None` ならアイコン無し。
    pub glyph: Option<u16>,
    /// 選択できるか。偽なら淡色で描き、キーボードでも飛ばす。
    pub enabled: bool,
    /// チェック済みか。真ならアイコン列にチェックマークを描く
    /// （[`glyph`](Self::glyph) より優先。標準メニューの `MF_CHECKED` と同じ位置）。
    pub checked: bool,
    /// 種別。
    pub kind: PopupItemKind,
}

impl PopupItem {
    /// 区切り線か。
    fn is_separator(&self) -> bool {
        matches!(self.kind, PopupItemKind::Separator)
    }

    /// サブメニュー（自前・OS 問わず）を持つか。
    fn has_submenu(&self) -> bool {
        matches!(
            self.kind,
            PopupItemKind::Submenu(_)
                | PopupItemKind::OsSubmenu(_)
                | PopupItemKind::LazySubmenu { .. }
        )
    }

    /// キーボード／マウスで選べる項目か。
    fn selectable(&self) -> bool {
        !self.is_separator() && self.enabled
    }
}

/// ポップアップを `anchor`（スクリーン座標）へ出し、選ばれたコマンド id を返す。
///
/// 戻り値は `TrackPopupMenu(TPM_RETURNCMD)` と同じ意味論で、**0 は「何も選ばれなかった」**。
/// ウィンドウを作れなかったときだけ `None` を返す（呼び出し側は標準メニューへ落とす）。
///
/// `owner` は所有者ウィンドウ。OS のサブメニュー（#797）を開くときの `TrackPopupMenu` の
/// オーナーにもなるため、シェルメニューを装着しているときはメッセージ転送を受ける
/// メインウィンドウを渡すこと。
///
/// # Safety
///
/// UI スレッドから、有効な `owner` を渡して呼ぶこと。内部で自前のモーダルループを回すため、
/// 呼び出し元のスタックが戻るのはメニューが閉じたあと（`TrackPopupMenu` と同じ）。
///
/// `lazy` は [`PopupItemKind::LazySubmenu`] の中身の供給側（#1359）。遅延項目を持たない
/// メニューは `None` を渡す（遅延項目があるのに `None` なら、その項目は開かない）。
///
/// `exclude` は覆ってはいけない画面矩形（`TPMPARAMS.rcExclude` 相当、#2558）。押したコントロールの
/// 下端へ出すドロップダウンが渡す。カーソル位置へ出すメニューは `None`。
pub unsafe fn track(
    items: &[PopupItem],
    style: MenuPopupStyle,
    owner: HWND,
    anchor: (i32, i32),
    exclude: Option<RECT>,
    lazy: Option<&dyn LazySubmenuSource>,
) -> Option<usize> {
    unsafe { session::run(items, style, owner, anchor, exclude, lazy) }
}

/// 項目の文言を測る／描くときの `DT_*` フラグ。
///
/// **測定と描画で必ず同じものを使う**（片方だけ `DT_HIDEPREFIX` を落とすと、`&` 1 文字ぶん
/// 幅がずれて末尾が省略記号で切れる）。
///
/// `DT_HIDEPREFIX` は文言の `&`（`開く(&O)` のアクセラレータ表記）を**消して描く**指定。
/// Windows 11 の標準メニューも既定ではアクセラレータの下線を出さない（Alt を押すと出る）ため、
/// これが置き換え前と同じ姿になる。`DT_NOPREFIX` にすると `&` がそのまま表示される。
pub(crate) const LABEL_TEXT_FLAGS: u32 = {
    use windows::Win32::Graphics::Gdi::{DT_HIDEPREFIX, DT_LEFT, DT_SINGLELINE, DT_VCENTER};
    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_HIDEPREFIX.0
};

/// ポップアップの配色。トークンからの導出規則をここ 1 か所に置く。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MenuColors {
    /// 地の色。Acrylic が効いているときは塗らない。
    pub background: COLORREF,
    /// 外周 1px の枠。
    pub border: COLORREF,
    /// 通常項目の文字とアイコン。
    pub text: COLORREF,
    /// 無効項目の文字とアイコン。
    pub text_disabled: COLORREF,
    /// ホバー/選択中のバックプレート。
    pub hover_fill: COLORREF,
    /// ホバー/選択中の文字とアイコン。
    pub hover_text: COLORREF,
    /// 区切り線。
    pub separator: COLORREF,
    /// ハイコントラストか。角丸・Acrylic を張るかの判断に使う。
    pub high_contrast: bool,
}

impl MenuColors {
    /// カラートークンから配色を導出する。
    ///
    /// ライト/ダークのホバーは Fluent の `SubtleFillSecondary`（地の数階調ずれた淡色）で、
    /// 文字色は据え置き。**ハイコントラストだけは選択の地が `COLOR_HIGHLIGHT` へ跳ぶ**ので
    /// 文字とアイコンも `COLOR_HIGHLIGHTTEXT` へ差し替える。この出し分けができることが、
    /// 自前ポップアップにしてハイコントラストでもアイコンを出せるようになった理由（#1110）。
    pub fn from_tokens(t: &ColorTokens) -> Self {
        Self {
            background: t.solid_background_base,
            border: t.control_stroke_default,
            text: t.text_primary,
            text_disabled: t.text_disabled,
            hover_fill: if t.high_contrast {
                t.selection_fill
            } else {
                t.subtle_fill_secondary
            },
            hover_text: if t.high_contrast {
                t.selection_text
            } else {
                t.text_primary
            },
            separator: t.divider_stroke_default,
            high_contrast: t.high_contrast,
        }
    }

    /// `enabled` / `selected` の組から文字・アイコンの色を選ぶ。
    pub fn foreground(&self, enabled: bool, selected: bool) -> COLORREF {
        if !enabled {
            self.text_disabled
        } else if selected {
            self.hover_text
        } else {
            self.text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::{AccentColors, SystemColors};

    /// ハイコントラスト「砂漠」に近い合成システム配色（`menu_builder` のテストと同じ値）。
    fn high_contrast_sys() -> SystemColors {
        SystemColors {
            window: COLORREF(0x00_FF_FF_FF),
            window_text: COLORREF(0x00_3D_3D_3D),
            highlight: COLORREF(0x00_09_39_90),
            highlight_text: COLORREF(0x00_FF_FF_FF),
            gray_text: COLORREF(0x00_A0_A0_A0),
            hotlight: COLORREF(0x00_00_66_00),
        }
    }

    /// `COLORREF`（0x00BBGGRR）の相対輝度。
    fn luminance(c: COLORREF) -> f64 {
        let channel = |v: u32| {
            let s = (v & 0xFF) as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        let r = channel(c.0);
        let g = channel(c.0 >> 8);
        let b = channel(c.0 >> 16);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// WCAG のコントラスト比。
    fn contrast(a: COLORREF, b: COLORREF) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        let (hi, lo) = if x > y { (x, y) } else { (y, x) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn high_contrast_flips_the_foreground_with_the_selection() {
        // 受け入れ条件の核心（#1110 の解消）: ハイコントラストでは選択中の地が
        // `COLOR_HIGHLIGHT` へ跳ぶので、文字とアイコンも `COLOR_HIGHLIGHTTEXT` へ移す。
        // ここを 1 色に固定すると、選択中か非選択のどちらかでアイコンが読めなくなる。
        let tokens = ColorTokens::high_contrast(high_contrast_sys());
        let colors = MenuColors::from_tokens(&tokens);
        assert!(colors.high_contrast);
        assert_eq!(colors.foreground(true, false), tokens.text_primary);
        assert_eq!(colors.foreground(true, true), tokens.selection_text);
        assert_eq!(colors.hover_fill, tokens.selection_fill);

        // 両状態ともコントラストが確保されていること（4.5:1 = WCAG AA）。
        assert!(
            contrast(colors.foreground(true, false), colors.background) >= 4.5,
            "非選択"
        );
        assert!(
            contrast(colors.foreground(true, true), colors.hover_fill) >= 4.5,
            "選択中"
        );
    }

    #[test]
    fn light_and_dark_keep_one_foreground_across_states() {
        // ライト/ダークのホバーは地の数階調ずれた淡色なので、文字色は据え置きで足りる。
        for is_dark in [false, true] {
            let tokens = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let colors = MenuColors::from_tokens(&tokens);
            assert!(!colors.high_contrast, "is_dark={is_dark}");
            assert_eq!(colors.foreground(true, false), tokens.text_primary);
            assert_eq!(colors.foreground(true, true), tokens.text_primary);
            assert_eq!(colors.hover_fill, tokens.subtle_fill_secondary);

            // ホバー地の上でも本文コントラストを保てていること。
            assert!(
                contrast(colors.foreground(true, true), colors.hover_fill) >= 4.5,
                "is_dark={is_dark}"
            );
        }
    }

    /// Acrylic の可否はテーマの 1 つの述語からそのまま運ばれる（#1421）。
    ///
    /// `MenuPopupStyle::from_theme` はポップアップのスタイルを作る唯一の口なので、ここが
    /// 落ちていると「Mica は切れたのにメニューだけ透ける」状態になる。
    #[test]
    fn the_style_carries_the_backdrop_decision_from_the_theme() {
        use crate::domain::config::ThemeConfig;

        let auto = Theme::new(&None);
        assert_eq!(
            MenuPopupStyle::from_theme(&auto).backdrop,
            auto.backdrop_requested()
        );

        let off = Theme::new(&Some(ThemeConfig {
            backdrop: "off".to_string(),
            ..Default::default()
        }));
        assert!(!MenuPopupStyle::from_theme(&off).backdrop);
    }

    #[test]
    fn disabled_items_use_the_disabled_token_in_every_theme() {
        for tokens in [
            ColorTokens::new(false, AccentColors::DEFAULT),
            ColorTokens::new(true, AccentColors::DEFAULT),
            ColorTokens::high_contrast(high_contrast_sys()),
        ] {
            let colors = MenuColors::from_tokens(&tokens);
            // 無効項目は選択状態に関わらず淡色（無効項目はそもそも選択できない）。
            assert_eq!(colors.foreground(false, false), tokens.text_disabled);
            assert_eq!(colors.foreground(false, true), tokens.text_disabled);
        }
    }
}
