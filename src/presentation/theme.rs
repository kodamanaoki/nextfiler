pub mod color_tokens;
pub mod typography;

pub use color_tokens::{AccentColors, ColorTokens, SystemColors};
pub use typography::TextStyle;

use crate::infrastructure::registry::RegKey;
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Gdi::CreateFontIndirectW;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::UI::WindowsAndMessaging::{
    NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SystemParametersInfoW,
};
use windows::core::{PCWSTR, w};

/// タブバー描画用カラーセット
#[derive(Debug, Clone, Copy)]
pub struct TabColors {
    /// 選択中タブの背景色
    pub tab_selected_bg: COLORREF,
    /// 非選択タブの背景色
    pub tab_normal_bg: COLORREF,
    /// ホバー中タブの背景色
    pub tab_hover_bg: COLORREF,
    /// タブテキスト色
    pub tab_text_color: COLORREF,
    /// クローズボタン通常色
    pub tab_close_normal_color: COLORREF,
    /// クローズボタンホバー色
    pub tab_close_hover_color: COLORREF,
    /// 非選択タブの下辺区切り線色
    pub tab_separator_color: COLORREF,
    /// 選択中タブのテキスト色。ハイコントラストでは選択タブの地が `COLOR_HIGHLIGHT` になるため
    /// 通常タブと文字色が分かれる。ライト/ダークでは [`tab_text_color`](Self::tab_text_color) と同値。
    pub tab_selected_text_color: COLORREF,
    /// ハイコントラストで hover を示す 1px 枠の色（#905）。
    pub hover_stroke: COLORREF,
    /// 読み込み中スピナー（進行リング）の色（#679）。
    pub tab_spinner_color: COLORREF,
    /// これ以上送れない横スクロールのシェブロン色（#1257）。押しても何も起きないことを見た目で示す。
    pub tab_disabled_text_color: COLORREF,
    /// ハイコントラスト配色か（角丸と hover 塗りを落とす, #905）。
    pub high_contrast: bool,
    /// タブの色分け（#1437）の帯に使う実効色。並びは
    /// [`TagColor::ALL`](crate::domain::tag::TagColor::ALL) と同順。ハイコントラストでは
    /// 全て `None`（バッジ・タグ色帯と同じ判断、`tag_badges` モジュールドキュメント参照）。
    pub tab_accent: [Option<COLORREF>; crate::domain::tag::TagColor::ALL.len()],
}

impl Default for TabColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

impl TabColors {
    /// タブの色分け（#1437）で `color` を帯に描くときの実効色。ハイコントラストでは `None`。
    pub fn accent_for(&self, color: crate::domain::tag::TagColor) -> Option<COLORREF> {
        let index = crate::domain::tag::TagColor::ALL
            .iter()
            .position(|c| *c == color)?;
        self.tab_accent[index]
    }

    /// カラートークンからタブ配色を導出する。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        let tab_accent = {
            // 長さは `TagColor::ALL` から取る。直書きすると色を足したとき添字が溢れて起動時に落ちる。
            let mut accents = [None; crate::domain::tag::TagColor::ALL.len()];
            for (i, color) in crate::domain::tag::TagColor::ALL.iter().enumerate() {
                accents[i] =
                    crate::presentation::itemviews::tag_badges::palette_colorref(*color, tokens);
            }
            accents
        };
        Self {
            // ハイコントラストでは地とレイヤーが同色なので、選択タブは選択面（`COLOR_HIGHLIGHT`）
            // で塗って通常タブと区別する。ライト/ダークは従来どおりレイヤー色。
            tab_selected_bg: if tokens.high_contrast {
                tokens.selection_fill
            } else {
                tokens.layer_fill_default
            },
            tab_normal_bg: tokens.solid_background_base,
            tab_hover_bg: tokens.subtle_fill_secondary,
            tab_text_color: tokens.text_primary,
            tab_close_normal_color: tokens.text_secondary,
            tab_close_hover_color: tokens.system_fill_critical,
            tab_separator_color: tokens.divider_stroke_default,
            tab_selected_text_color: if tokens.high_contrast {
                tokens.selection_text
            } else {
                tokens.text_primary
            },
            hover_stroke: tokens.hover_stroke,
            // 進行リングは Win11 の ProgressRing に倣ってアクセント色。ハイコントラストでは
            // アクセントを使わず、地の上で必ず読める文字色へ倒す（#905 と同じ扱い）。
            tab_spinner_color: if tokens.high_contrast {
                tokens.text_primary
            } else {
                tokens.accent_fill_default
            },
            tab_disabled_text_color: tokens.text_disabled,
            high_contrast: tokens.high_contrast,
            tab_accent,
        }
    }
}

/// コマンドバー（#677）描画用カラーセット。
///
/// WinUI の `AppBarButton` に倣い、通常時は背景と一体（枠なし・塗りなし）で、
/// hover / pressed のときだけ subtle なバックプレートを敷く。ライトテーマでは
/// `SubtleFillColorTertiary`（pressed）が `SubtleFillColorSecondary`（hover）より
/// **淡い**が、これは WinUI の規定どおりで、押下の手応えは「hover から一段引く」
/// ことで表現される。
#[derive(Debug, Clone, Copy)]
pub struct CommandBarColors {
    /// バーの地。親ウィンドウの `WM_PAINT` と同じ色を敷き、帯として溶け込ませる。
    pub bar_bg: COLORREF,
    /// hover 中のボタンのバックプレート。
    pub button_hover_bg: COLORREF,
    /// 押下中のボタンのバックプレート。
    pub button_pressed_bg: COLORREF,
    /// 実行可能なボタンのグリフ色。
    pub icon: COLORREF,
    /// 実行不能なボタンのグリフ色。
    pub icon_disabled: COLORREF,
    /// ボタン群と「…」の間の区切り線。
    pub separator: COLORREF,
    /// キーボードフォーカス中のボタンの枠線。
    pub focus_stroke: COLORREF,
    /// ハイコントラストで hover / pressed を示す 1px 枠の色（#905）。
    pub hover_stroke: COLORREF,
    /// ハイコントラスト配色か。真のとき角丸を落とし、hover / pressed を塗りではなく枠で描く。
    pub high_contrast: bool,
}

impl Default for CommandBarColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

/// パンくずバー（#676）描画用カラーセット。
#[derive(Debug, Clone, Copy)]
pub struct BreadcrumbColors {
    /// 帯の背景色
    pub bg: COLORREF,
    /// セグメントのラベル色
    pub text_color: COLORREF,
    /// ホバー中セグメントのバックプレート色
    pub hover_bg: COLORREF,
    /// 押下中セグメントのバックプレート色
    pub pressed_bg: COLORREF,
    /// セグメント間シェブロンの色（ラベルより一段弱い）
    pub chevron_color: COLORREF,
    /// ハイコントラストで hover / pressed を示す 1px 枠の色（#905）。
    pub hover_stroke: COLORREF,
    /// ハイコントラスト配色か。真のとき角丸を落とし、hover / pressed を塗りではなく枠で描く。
    pub high_contrast: bool,
    /// 入力欄の島（#2609）の不透明な地。編集時の COMBOBOX・DriveBar の島と同じ `input_field_fill`。
    pub field_bg: COLORREF,
    /// 帯全体に hover したときの島の地。ハイコントラストでは面を変えず [`field_bg`](Self::field_bg) と同値。
    pub field_hover_bg: COLORREF,
    /// 入力欄の島の 1px 枠。
    pub field_border: COLORREF,
}

impl Default for BreadcrumbColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

/// DriveBar（#832）描画用カラーセット。
///
/// Mica 帯上の「不透明の島」として描くため、帯（`solid_background_base`）と区別できる
/// 入力欄の面（`input_field_fill`。アドレスバーの島・編集時の COMBOBOX と共通, #2609）で
/// フィールドを塗り、`control_stroke` の 1px 枠で縁取る。文字はコンボの選択値なので主要テキスト、シェブロンは一段弱い補助色。
#[derive(Debug, Clone, Copy)]
pub struct DriveBarColors {
    /// 帯の地（島の外周）。非 Mica 時のみ使う。Mica 時は塗らずグラスを残すため島の外は透過。
    pub band_bg: COLORREF,
    /// 島（フィールド）の不透明な地。
    pub field_bg: COLORREF,
    /// hover 時の島の地。
    pub field_hover_bg: COLORREF,
    /// 島の 1px 枠。
    pub field_border: COLORREF,
    /// ドライブ名の文字色。
    pub text_color: COLORREF,
    /// ドロップダウン用シェブロンの色（文字より一段弱い）。
    pub chevron_color: COLORREF,
    /// キーボードフォーカス時の枠色。
    pub focus_stroke: COLORREF,
    /// ハイコントラストで hover を示す 1px 枠の色（#905）。
    pub hover_stroke: COLORREF,
    /// ハイコントラスト配色か。真のとき角丸を落とし、hover を塗りではなく枠で描く。
    pub high_contrast: bool,
}

impl Default for DriveBarColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

impl DriveBarColors {
    /// カラートークンから DriveBar 配色を導出する。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            band_bg: tokens.solid_background_base,
            // アドレスバーの島・編集時の COMBOBOX と同じ面（#2609）。
            field_bg: tokens.input_field_fill,
            // 島の上での hover はコマンドバーの hover と同じ subtle 表現を、島の面の上へ
            // 合成した値（地へ合成済みの値だとダークで島より暗くなる, #2609）。
            field_hover_bg: tokens.input_field_hover_fill,
            field_border: tokens.control_stroke_default,
            text_color: tokens.text_primary,
            chevron_color: tokens.text_secondary,
            focus_stroke: tokens.focus_stroke,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
        }
    }
}

impl CommandBarColors {
    /// カラートークンからコマンドバー配色を導出する。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            bar_bg: tokens.solid_background_base,
            button_hover_bg: tokens.subtle_fill_secondary,
            button_pressed_bg: tokens.subtle_fill_tertiary,
            icon: tokens.text_primary,
            icon_disabled: tokens.text_disabled,
            separator: tokens.divider_stroke_default,
            focus_stroke: tokens.focus_stroke,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
        }
    }
}

impl BreadcrumbColors {
    /// カラートークンからパンくず配色を導出する。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            // 帯はアドレスバー（COMBOBOX）と入れ替わるため、同じ面色に乗る
            bg: tokens.solid_background_base,
            text_color: tokens.text_primary,
            // セグメントのバックプレートは島の上に載る（#2609）ので、島の面へ合成した値を使う。
            hover_bg: tokens.input_field_hover_fill,
            pressed_bg: tokens.input_field_pressed_fill,
            chevron_color: tokens.text_secondary,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
            field_bg: tokens.input_field_fill,
            // HC は面を塗り替えず枠で示す（面の中間色が作れない）。
            field_hover_bg: if tokens.high_contrast {
                tokens.input_field_fill
            } else {
                crate::presentation::motion::lerp_color(
                    tokens.input_field_fill,
                    tokens.input_field_hover_fill,
                    0.5,
                )
            },
            field_border: tokens.control_stroke_default,
        }
    }
}

/// ホーム画面（#681）のカード描画用カラーセット。
///
/// カードは**ページの地の上に浮く面**なので、面色はコンテンツレイヤーではなく
/// `CardBackgroundFillColor*` を使う（`ColorTokens::card_fill_*`）。ページ自体の地は
/// リスト本体と同じ `layer_fill_default` で、ペインの中身としてリスト表示と地続きに見せる。
#[derive(Debug, Clone, Copy)]
pub struct HomeColors {
    /// ページの地。
    pub page_bg: COLORREF,
    /// カードの面。
    pub card_bg: COLORREF,
    /// hover 時のカードの面。
    pub card_hover_bg: COLORREF,
    /// カードの 1px 枠。
    pub card_border: COLORREF,
    /// カード見出し・セクション見出しの文字色。
    pub text_color: COLORREF,
    /// 副題（容量文言・ファイルの所在）の文字色。
    pub subtext_color: COLORREF,
    /// 容量バーの溝（未使用領域）。
    pub bar_track: COLORREF,
    /// 容量バーの使用領域。
    pub bar_fill: COLORREF,
    /// 空きが少ないドライブの使用領域（Explorer と同じ「残りわずか」の警告色）。
    pub bar_fill_low: COLORREF,
    /// キーボードフォーカス時の枠色。
    pub focus_stroke: COLORREF,
    /// ハイコントラストで hover を示す 1px 枠の色（#905）。
    pub hover_stroke: COLORREF,
    /// ハイコントラスト配色か。真のとき角丸を落とし、hover を塗りではなく枠で描く。
    pub high_contrast: bool,
}

impl Default for HomeColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

impl HomeColors {
    /// カラートークンからホーム画面の配色を導出する。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            page_bg: tokens.layer_fill_default,
            card_bg: tokens.card_fill_default,
            card_hover_bg: tokens.card_fill_secondary,
            card_border: tokens.control_stroke_on_layer,
            text_color: tokens.text_primary,
            subtext_color: tokens.text_secondary,
            // 溝はカードの面より一段沈んで見える必要がある。カード上の subtle 表現と同じ
            // トークンを使うとカードの面と近すぎるため、枠と同じ濃さの面を使う。
            bar_track: tokens.subtle_fill_tertiary,
            bar_fill: tokens.accent_fill_default,
            bar_fill_low: tokens.system_fill_critical,
            focus_stroke: tokens.focus_stroke,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl From<&str> for ThemeMode {
    fn from(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            _ => ThemeMode::System,
        }
    }
}

pub struct Theme {
    pub mode: ThemeMode,
    pub font_family: Option<String>,
    pub font_size: Option<i32>,
    pub dpi: u32,
    /// 現在のモードとシステムアクセントから組み立てた配色トークン。
    /// システム設定の変更（ダーク/ライト・アクセント）は `WM_SETTINGCHANGE "ImmersiveColorSet"`
    /// を受けた [`refresh_colors`](Self::refresh_colors) で反映する。
    colors: ColorTokens,
    /// ハイコントラストが有効か（#905）。[`refresh_colors`](Self::refresh_colors) で読み直す。
    ///
    /// 問い合わせのたびに `SPI_GETHIGHCONTRAST` を叩かず保持するのは、
    /// [`get_current_mode`](Self::get_current_mode) がコントロールごとに呼ばれるため。
    high_contrast: bool,
    /// 利用者が `[theme] backdrop` で半透明のバックドロップを許しているか（#1421）。
    /// 自動判定（ハイコントラスト・OS の対応可否）とは独立した**手動の**スイッチで、
    /// 両者を掛け合わせた結論は [`backdrop_requested`](Self::backdrop_requested) が持つ。
    backdrop_allowed: bool,
    /// 利用者が `[theme] animations` でアプリ内アニメーションを許しているか（#1421）。
    /// 実際に動くかはシステム設定とハイコントラストにも依るため、
    /// [`motion`](crate::presentation::motion) 側の写しと掛け合わせて決まる。
    animations_allowed: bool,
    /// 利用者が `[theme] alternating_rows` で交互行色を求めているか（#1430）。
    /// ハイコントラストとの掛け合わせは
    /// [`alternating_row_fill`](Self::alternating_row_fill) が持つ。
    alternating_rows: bool,
    /// `[theme] alternating_row_light` / `_dark` の解釈済みの色（#1430）。読めない綴りは
    /// **構築時に捨てて** `None` にする——描画のたびに解釈し直すと、可視行ごとに走る経路へ
    /// 文字列処理が乗る。
    alternating_light: Option<COLORREF>,
    alternating_dark: Option<COLORREF>,
}

impl Theme {
    pub fn new(config: &Option<crate::domain::config::ThemeConfig>) -> Self {
        // `None`（`[theme]` セクションごと無い）は既定の `ThemeConfig` と同じ意味になる。
        // `mode` の空文字は `System` へ、`backdrop` / `animations` の空文字は `"auto"` へ
        // 倒れるので、分岐を持たずに済む。
        let config = config.clone().unwrap_or_default();
        let (backdrop_allowed, animations_allowed) =
            (config.backdrop_allowed(), config.animations_allowed());
        // 交互行色の上書き（#1430）はここで一度だけ解釈する。読めない綴りはそのキーだけを
        // 捨てて導出色へ落ちる（`[file_colors]` と同じ規約）。
        let parse = |text: &Option<String>| {
            text.as_deref()
                .and_then(color_tokens::parse_hex_rgb)
                .map(color_tokens::to_colorref)
        };
        let (alternating_light, alternating_dark) = (
            parse(&config.alternating_row_light),
            parse(&config.alternating_row_dark),
        );
        let mut theme = Self {
            mode: ThemeMode::from(config.mode.as_str()),
            font_family: config.font_family,
            font_size: config.font_size,
            dpi: 96, // Default DPI
            colors: ColorTokens::default(),
            high_contrast: false,
            backdrop_allowed,
            animations_allowed,
            alternating_rows: config.alternating_rows,
            alternating_light,
            alternating_dark,
        };
        theme.refresh_colors();
        theme
    }

    /// 現在のモードとシステムアクセントからカラートークンを組み立て直す。
    ///
    /// ハイコントラストが有効なときは設定モード（ライト/ダーク）に関わらずシステム配色を採る。
    /// 利用者がアクセシビリティのために選んだ配色を、アプリの好みで上書きしないため。
    pub fn refresh_colors(&mut self) {
        self.high_contrast = is_high_contrast();
        if self.high_contrast {
            self.colors = ColorTokens::high_contrast(SystemColors::query());
            return;
        }
        let is_dark = self.get_current_mode() == ThemeMode::Dark;
        self.colors = ColorTokens::new(is_dark, color_tokens::system_accent());
    }

    /// ハイコントラストが有効か（最後の [`refresh_colors`](Self::refresh_colors) 時点）。
    pub fn is_high_contrast(&self) -> bool {
        self.high_contrast
    }

    /// 半透明のシステムバックドロップを**要求してよいか**（#1421）。
    ///
    /// 手動設定（`[theme] backdrop`）とハイコントラストの掛け合わせで、メインウィンドウの Mica
    /// （[`apply_window_frame_attributes`](Self::apply_window_frame_attributes)）とポップアップ
    /// メニューの Acrylic（[`MenuPopupStyle`](crate::presentation::components::popup_menu::MenuPopupStyle)）が
    /// **同じ 1 つの判定**を見る。真でも OS が受理するとは限らない（非対応 OS は属性の設定自体が
    /// 失敗する）ので、「要求してよいか」であって「効いているか」ではない。
    pub fn backdrop_requested(&self) -> bool {
        self.backdrop_allowed && !self.high_contrast
    }

    /// 利用者がアプリ内アニメーションを許しているか（#1421、`[theme] animations`）。
    ///
    /// 実際に動くかはシステム設定にも依る。掛け合わせた結論は
    /// [`motion::animations_enabled`](crate::presentation::motion::animations_enabled) が持ち、
    /// ここはその写しへ配る値（`LayoutController::apply_theme_all` が publish する）。
    pub fn animations_allowed(&self) -> bool {
        self.animations_allowed
    }

    /// 詳細（List）表示で 1 行おきに敷く帯の色（#1430）。`None` は**帯を描かない**。
    ///
    /// # 値を `Theme` が運ぶ理由
    ///
    /// ビューを作る [`ItemListView::new`] とテーマを当て直す `ItemListView::apply_theme` は
    /// **どちらも `&Theme` を受け取る**。ここへ載せておけば、ビューの生成・テーマ再適用・設定
    /// 変更（`AppMessage::SettingsChanged` が `Theme::new` を作り直す）のすべてが自動で覆われる。
    /// 値を別経路で配ると、新しく作ったタブだけ設定が効かないまま残る（#1429 の
    /// `PaneManager::apply_inactive_dim` が「新しく作ったビューは 0 で始まる」と断っているのと
    /// 同じ穴で、そちらは配り直す口を別に要する）。
    ///
    /// **ハイコントラストでは常に `None`。** 「見える／見えない」の 2 値で組まれた配色へ淡い帯を
    /// 足しても、行を追う手掛かりは増えずコントラストだけが落ちる（#905 / #865 / #1429 と同じ
    /// 判断。`docs/dev/specs/ui/theme.md` §2.5.1）。
    ///
    /// [`ItemListView::new`]: crate::presentation::itemviews::item_list_view::ItemListView::new
    pub fn alternating_row_fill(&self) -> Option<COLORREF> {
        if !self.alternating_rows || self.high_contrast {
            return None;
        }
        let overridden = if self.get_current_mode() == ThemeMode::Dark {
            self.alternating_dark
        } else {
            self.alternating_light
        };
        Some(overridden.unwrap_or(self.colors.list_alternating_fill))
    }

    /// 現在の配色トークン。アプリ内の描画色はすべてここから導出する。
    pub fn colors(&self) -> &ColorTokens {
        &self.colors
    }

    /// スケーリングされた値を計算する
    pub fn scale(&self, value: i32) -> i32 {
        (value * self.dpi as i32) / 96
    }

    /// 現在の DPI（`scale` の逆算などに使う）。
    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    /// 本文（Body）フォントを作成する。メインUI（リスト・ツリー・アドレスバー等）用。
    pub fn create_font(
        &self,
    ) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
        let font = self.create_text_font(TextStyle::Body);
        if font.is_invalid() {
            Err(windows::core::Error::from_thread())
        } else {
            Ok(font)
        }
    }

    /// タイプランプの `style` に沿ったフォントを作成する。
    /// ユーザー設定 `font_family` / `font_size` が指定されていればそれを尊重する。
    ///
    /// 呼び出し元は不要になったフォントを `DeleteObject` で解放する責任を持つ。
    pub fn create_text_font(&self, style: TextStyle) -> windows::Win32::Graphics::Gdi::HFONT {
        typography::create_font(style, self.dpi, self.font_family.as_deref(), self.font_size)
    }

    /// システムのメニューフォントを作成する (AddressBar, Toolbar等用)
    pub fn create_system_menu_font(
        &self,
    ) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
        create_menu_font(self.dpi)
    }

    /// 現在のテーマモードに応じたタブカラーを返す
    pub fn tab_colors(&self) -> TabColors {
        TabColors::from_tokens(&self.colors)
    }

    /// 現在のテーマモードに応じたコマンドバーの配色を返す（#677）。
    pub fn command_bar_colors(&self) -> CommandBarColors {
        CommandBarColors::from_tokens(&self.colors)
    }

    pub fn breadcrumb_colors(&self) -> BreadcrumbColors {
        BreadcrumbColors::from_tokens(&self.colors)
    }

    /// 現在のテーマモードに応じた DriveBar の配色を返す（#832）。
    pub fn drive_bar_colors(&self) -> DriveBarColors {
        DriveBarColors::from_tokens(&self.colors)
    }

    /// 現在のテーマモードに応じたホーム画面（#681）の配色を返す。
    pub fn home_colors(&self) -> HomeColors {
        HomeColors::from_tokens(&self.colors)
    }

    pub fn apply_dark_mode_to_window(&self, hwnd: HWND) {
        let mode = self.get_current_mode();
        let is_dark = mode == ThemeMode::Dark;
        crate::presentation::dark_mode::allow_dark_mode_for_window(hwnd, is_dark);
        if is_dark {
            unsafe {
                let _ = windows::Win32::UI::Controls::SetWindowTheme(
                    hwnd,
                    w!("DarkMode_ItemsView"),
                    PCWSTR::null(),
                );
            }
        } else {
            unsafe {
                let _ = windows::Win32::UI::Controls::SetWindowTheme(
                    hwnd,
                    PCWSTR::null(),
                    PCWSTR::null(),
                );
            }
        }
    }

    /// メインウィンドウのフレームに DWM 属性を適用する。
    ///
    /// - `DWMWA_USE_IMMERSIVE_DARK_MODE`: タイトルバーの明暗をテーマへ揃える。
    /// - `DWMWA_SYSTEMBACKDROP_TYPE` = `DWMSBT_MAINWINDOW`: タイトルバー／フレームを Mica にする。
    ///   壁紙とテーマに追従し、非アクティブ時は DWM 標準の挙動で中立色へ沈む。
    ///
    /// Mica は Windows 11 build 22621+ でのみ有効。それ以前では属性が未知として
    /// `DwmSetWindowAttribute` が失敗を返すだけなので、明示的なビルド判定は置かず、
    /// 従来の不透明なタイトルバーへそのままフォールバックさせる。
    ///
    /// タブをタイトルバーへ載せていない現レイアウトでは、Mica Alt（`DWMSBT_TABBEDWINDOW`）
    /// ではなく通常の Mica を使う。
    ///
    /// なお Mica が出るのはフレーム領域だけで、クライアント領域へ透かすには
    /// `DwmExtendFrameIntoClientArea` によるフレーム延長（`header_height` ぶん）と、
    /// その領域を GDI で塗らない描画側の対応が要る（#822）。ヘッダー帯の子（パンくず／
    /// コマンドバー）は #676 / #677 で自前描画へ移ったため、延長領域のグラス面へ
    /// アルファ付きで描き直せる（背景はアルファ 0＝Mica、文字・アイコンはアルファ 255）。
    ///
    /// 戻り値は Mica（システムバックドロップ）が受理されたか（＝OS の帯延長対応可否）。呼び出し元は
    /// これを保持し、親 WM_PAINT の帯クリアや子 renderer のグラス描画切替に使う。非対応 OS
    /// （属性が未知で `DwmSetWindowAttribute` が失敗）では延長せず、従来の不透明帯へフォールバックする。
    ///
    /// `extend` は帯を実際に延長するか。Omnibar 編集モード中（#833）は COMBOBOX が延長フレーム上で
    /// 退色するため `false` を渡して延長量を 0 に畳み、帯を一時的に不透明化する（Mica 受理可否
    /// 自体は戻り値でそのまま返す）。
    ///
    /// `[theme] backdrop = "off"`（#1421）ではハイコントラストと同じ経路へ落ち、戻り値も
    /// `false` になる（＝帯は従来の不透明描画）。判定は
    /// [`backdrop_requested`](Self::backdrop_requested) が持つ。
    pub fn apply_window_frame_attributes(
        &self,
        hwnd: HWND,
        header_height: i32,
        extend: bool,
    ) -> bool {
        use windows::Win32::Graphics::Dwm::{
            DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
            DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
        };
        use windows::Win32::UI::Controls::MARGINS;

        let is_dark = self.get_current_mode() == ThemeMode::Dark;
        let dark: u32 = if is_dark { 1 } else { 0 };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );

            // ハイコントラストでは Mica を張らない（#905）。壁紙を透かす半透明の地は、
            // システム配色が保証しようとしているコントラストをそのまま壊す。設定で切った場合
            // （#1421）も同じで、帯の延長も 0 へ畳んで非対応 OS と同じ「不透明な帯」へ落とす。
            //
            // `DWMSBT_NONE` を**明示的に**入れるのが要点。属性はウィンドウに残るので、
            // Mica を張ったまま実行中にハイコントラストへ切り替わった場合（あるいは設定
            // ダイアログで切った場合）、設定し直さないと直前の `DWMSBT_MAINWINDOW` が生き続ける。
            // DWM 自身もハイコントラストではバックドロップを無効化するが、その暗黙の振る舞いに
            // 依存しない。
            if !self.backdrop_requested() {
                let backdrop = DWMSBT_NONE;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    &backdrop as *const _ as *const std::ffi::c_void,
                    std::mem::size_of_val(&backdrop) as u32,
                );
                let margins = MARGINS {
                    cxLeftWidth: 0,
                    cxRightWidth: 0,
                    cyTopHeight: 0,
                    cyBottomHeight: 0,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
                return false;
            }

            let backdrop = DWMSBT_MAINWINDOW;
            // Mica の受理可否をそのまま帯延長の可否に使う。DWMWA_SYSTEMBACKDROP_TYPE は
            // Windows 11 22000+ でのみ既知の属性で、それ以前では E_INVALIDARG を返す。
            let backdrop_ok = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const _ as *const std::ffi::c_void,
                std::mem::size_of_val(&backdrop) as u32,
            )
            .is_ok();

            // Mica が有効かつ延長要求があるときだけ帯高さぶんフレームを上へ延長する。無効／編集中
            // （#833）は延長量 0（＝クライアント全面が通常描画）に戻し、従来の不透明帯を保つ。
            let top = if backdrop_ok && extend {
                header_height.max(0)
            } else {
                0
            };
            let margins = MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: top,
                cyBottomHeight: 0,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            backdrop_ok
        }
    }

    /// フレーム延長量だけを設定し直す（#833）。ダーク／バックドロップ属性は触らず、
    /// `DwmExtendFrameIntoClientArea` の `cyTopHeight` のみを 0↔帯高さで切り替える軽い入口。
    /// Omnibar 編集モードの出入りで帯の Mica を実効切り替えするために使う（Mica 受理可否の
    /// 再問い合わせを避け、ちらつき要因を減らす）。
    pub fn set_header_frame_extension(&self, hwnd: HWND, top: i32) {
        use windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
        use windows::Win32::UI::Controls::MARGINS;
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: top.max(0),
            cyBottomHeight: 0,
        };
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
    }

    /// 実効テーマモード。`System` はレジストリから解決する。
    ///
    /// ハイコントラスト中は**設定に関わらず `Light` を返す**（#905）。この 1 点で、タイトルバーの
    /// ダーク属性・`SetWindowTheme(DarkMode_*)`・アドレスバー / ステータスバーのダーク化がすべて
    /// 抑止され、システムコントロールは OS のハイコントラストテーマで描かれる。実際の配色は
    /// [`colors`](Self::colors) が返すハイコントラストのトークンが担うため、ここが `Light` でも
    /// 自前描画の面が白くなることはない。
    pub fn get_current_mode(&self) -> ThemeMode {
        // `System` の解決に要るレジストリ読みは、ハイコントラストで結果が捨てられる場合は
        // そもそも走らせない。
        if self.high_contrast {
            return effective_mode(self.mode, true, false);
        }
        effective_mode(self.mode, false, is_system_dark_mode())
    }

    /// 実効モードが暗色か。
    ///
    /// `SetWindowTheme(DarkMode_*)` を配るかどうかの判定に使う。
    /// [`get_current_mode`](Self::get_current_mode) がハイコントラスト中に `Light` を返すので、
    /// ここも自動的に「ハイコントラストでは暗色化しない」になる（#905）。
    pub fn is_dark(&self) -> bool {
        self.get_current_mode() == ThemeMode::Dark
    }
}

/// システムのメニューフォント（`lfMenuFont`）を `dpi` に合わせて作る。
///
/// `Theme` を持たない自前ポップアップメニュー（#853）からも使うため、`Theme` のメソッドでは
/// なく自由関数にしてある（[`Theme::create_system_menu_font`] はこれへ委譲する）。ここが
/// 参照するのは DPI だけで、利用者のフォント設定（`font_family` / `font_size`）は**通さない**
/// ——置き換え対象の標準メニューが `lfMenuFont` で描かれているため、そちらへ揃える。
///
/// 呼び出し元は不要になったフォントを `DeleteObject` で解放する責任を持つ。
pub fn create_menu_font(
    dpi: u32,
) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
    unsafe {
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };

        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut std::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;

        // lfMenuFont を使用
        let mut logfont = ncm.lfMenuFont;

        // SystemParametersInfo returns metrics for 96 DPI usually.
        // We need to rescale the height manually based on the theme's current DPI.
        logfont.lfHeight = (logfont.lfHeight * dpi as i32) / 96;

        // Cap the height to avoid overflow in small bars (around 11pt equivalent)
        let max_scaled_height = -((11 * dpi as i32) / 72);
        if logfont.lfHeight < max_scaled_height {
            logfont.lfHeight = max_scaled_height;
        }

        Ok(CreateFontIndirectW(&logfont))
    }
}

/// 設定モード・ハイコントラスト・システムのダーク設定から実効モードを決める（#905）。
///
/// `Theme` から切り出した純関数。ハイコントラストの状態は OS 設定なのでテストから作れないが、
/// 決定規則そのものはここで固定できる。
fn effective_mode(mode: ThemeMode, high_contrast: bool, system_dark: bool) -> ThemeMode {
    if high_contrast {
        return ThemeMode::Light;
    }
    match mode {
        ThemeMode::System => {
            if system_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }
        }
        m => m,
    }
}

/// システムがダークモードかどうかを判定する
///
/// `AppsUseLightTheme` は「ライトなら 1」なので 0 のときだけダーク。値が無い・型が違う・キーが
/// 開けないといった読めない場合は**ライト扱い**（`false`）に落とす。この既定は Windows 側の
/// 既定（値未設定＝ライト）と一致しており、崩すと初期状態のマシンでいきなり暗くなる。
pub fn is_system_dark_mode() -> bool {
    RegKey::open(
        HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
    )
    .and_then(|k| k.read_dword("AppsUseLightTheme"))
    .is_some_and(|v| v == 0)
}

/// ハイコントラストが有効かを判定する（#905）。
///
/// `HCF_AVAILABLE`（＝切り替え可能）ではなく `HCF_HIGHCONTRASTON`（＝現に有効）だけを見る。
/// 問い合わせに失敗した場合は**無効扱い**に落とす。ハイコントラストでない機で誤って
/// システム配色へ倒れる方が、ハイコントラストの機で Fluent のまま残るより影響が広いため。
pub fn is_high_contrast() -> bool {
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};

    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `SPI_GETHIGHCONTRAST` は `cbSize` を埋めた `HIGHCONTRASTW` への書き込みを行う。
    //         バッファはこのスタック上の値で、サイズも構造体そのものと一致する。
    let ok = unsafe {
        SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut _ as *mut std::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    ok && hc.dwFlags.contains(HCF_HIGHCONTRASTON)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ThemeConfig;
    use crate::domain::tag::TagColor;

    /// タブの色帯（#1437）はハイコントラストでは全色 `None`（バッジ・タグ色帯と同じ判断）。
    #[test]
    fn tab_accent_hidden_in_high_contrast() {
        let tokens = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let colors = TabColors::from_tokens(&tokens);
        for color in TagColor::ALL {
            assert_eq!(
                colors.accent_for(*color),
                None,
                "{color:?} がハイコントラストで色を返している"
            );
        }
    }

    /// 入力欄の上の hover／押下は、島の面から「明暗の手前側」へ寄る（#2609）。ライトは面より
    /// 暗く、ダークは面より明るい。地へ合成済みの `subtle_fill_*` を島へ載せると、ダークで島より
    /// 暗い穴になって向きが反転する（セルフレビューの指摘）。DriveBar もこの値を共有する。
    #[test]
    fn hover_on_input_fields_moves_away_from_the_field_in_the_right_direction() {
        fn luma(c: COLORREF) -> u32 {
            let v = c.0;
            (v & 0xFF) + ((v >> 8) & 0xFF) + ((v >> 16) & 0xFF)
        }
        for is_dark in [false, true] {
            let tokens = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let crumb = BreadcrumbColors::from_tokens(&tokens);
            let drive = DriveBarColors::from_tokens(&tokens);
            let field = luma(tokens.input_field_fill);
            for (name, c) in [
                ("crumb.hover_bg", crumb.hover_bg),
                ("crumb.pressed_bg", crumb.pressed_bg),
                ("crumb.field_hover_bg", crumb.field_hover_bg),
                ("drive.field_hover_bg", drive.field_hover_bg),
            ] {
                let v = luma(c);
                if is_dark {
                    assert!(v > field, "ダークの {name} が島より暗い: {:#08x}", c.0);
                } else {
                    assert!(v < field, "ライトの {name} が島より明るい: {:#08x}", c.0);
                }
            }
        }
    }

    /// ヘッダーの入力欄 3 か所（パンくずの島・編集時の EDIT・DriveBar）が同じ面を共有する
    /// こと（#2609）。1 か所だけ別のトークンへ戻すと、パンくず ⇄ 編集の切り替えや隣の島との
    /// 並びで面の色が食い違う。
    #[test]
    fn header_input_fields_share_one_fill() {
        for is_dark in [false, true] {
            let tokens = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let crumb = BreadcrumbColors::from_tokens(&tokens);
            let drive = DriveBarColors::from_tokens(&tokens);
            assert_eq!(crumb.field_bg, tokens.input_field_fill, "is_dark={is_dark}");
            assert_eq!(drive.field_bg, tokens.input_field_fill, "is_dark={is_dark}");
        }
        // 実測した COMBOBOX の面（ライト #FFFFFF / ダーク #383838）。
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        assert_eq!(light.input_field_fill, COLORREF(0x00FF_FFFF));
        assert_eq!(dark.input_field_fill, COLORREF(0x0038_3838));
    }

    /// パンくずの入力欄の島（#2609）は帯・hover の面と区別でき、枠は面と区別できること。
    #[test]
    fn breadcrumb_colors_field_differs_from_band() {
        for is_dark in [false, true] {
            let c =
                BreadcrumbColors::from_tokens(&ColorTokens::new(is_dark, AccentColors::DEFAULT));
            assert_ne!(c.field_bg, c.bg, "is_dark={is_dark}: 島が帯に同化している");
            assert_ne!(
                c.field_border, c.field_bg,
                "is_dark={is_dark}: 枠が面に沈む"
            );
            assert_ne!(
                c.field_hover_bg, c.field_bg,
                "is_dark={is_dark}: hover で面が変わらない"
            );
            assert_ne!(
                c.field_hover_bg, c.hover_bg,
                "is_dark={is_dark}: hover が帯の hover と同値"
            );
        }
    }

    /// ハイコントラストの島はシステム色そのもの（枠 = WindowText、面 = Window）。
    /// `Theme::new` は実機の HC を読むので、トークンを直接組む。
    #[test]
    fn breadcrumb_colors_high_contrast_field_uses_system_colors() {
        let sys = SystemColors {
            window: COLORREF(0x00_10_20_30),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        };
        let c = BreadcrumbColors::from_tokens(&ColorTokens::high_contrast(sys));
        assert!(c.high_contrast);
        assert_eq!(c.field_border, sys.window_text);
        assert_eq!(c.field_bg, sys.window);
        assert_eq!(c.field_hover_bg, c.field_bg, "HC は面を塗り替えない");
    }

    /// タブの色帯（#1437）はライト/ダークで実効色が異なる。
    #[test]
    fn tab_accent_differs_between_light_and_dark() {
        let light = TabColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT));
        let dark = TabColors::from_tokens(&ColorTokens::new(true, AccentColors::DEFAULT));
        for color in TagColor::ALL {
            let l = light.accent_for(*color).expect("ライトでは色が出る");
            let d = dark.accent_for(*color).expect("ダークでは色が出る");
            assert_ne!(l.0, d.0, "{color:?} がライト/ダークで同じ色になっている");
        }
    }

    #[test]
    fn system_mode_resolves_from_the_os_setting() {
        assert_eq!(
            effective_mode(ThemeMode::System, false, true),
            ThemeMode::Dark
        );
        assert_eq!(
            effective_mode(ThemeMode::System, false, false),
            ThemeMode::Light
        );
    }

    #[test]
    fn explicit_modes_ignore_the_os_setting() {
        for system_dark in [false, true] {
            assert_eq!(
                effective_mode(ThemeMode::Dark, false, system_dark),
                ThemeMode::Dark
            );
            assert_eq!(
                effective_mode(ThemeMode::Light, false, system_dark),
                ThemeMode::Light
            );
        }
    }

    #[test]
    fn high_contrast_forces_light_regardless_of_setting_or_os() {
        // 実効モードが `Light` に落ちることが、タイトルバーのダーク属性・
        // `SetWindowTheme(DarkMode_*)`・アドレスバー/ステータスバーのダーク化を一括で
        // 抑止する仕組みそのもの（#905）。設定が Dark でも、OS がダークでも崩さない。
        for mode in [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark] {
            for system_dark in [false, true] {
                assert_eq!(
                    effective_mode(mode, true, system_dark),
                    ThemeMode::Light,
                    "mode={mode:?} system_dark={system_dark} でライトへ落ちていない"
                );
            }
        }
    }

    /// ハイコントラスト中は設定が `Dark` でも [`Theme::is_dark`] が偽を返すこと（#905 / #1362）。
    ///
    /// この 1 点で `SetWindowTheme(DarkMode_*)` の配布がすべて止まる。プレビューの子コントロール
    /// （本文の EDIT・検索の入力欄）もこの値でスクロールバーの明暗を決めるので、ここが真に
    /// 転ぶと OS のハイコントラストテーマの上へ暗色のつまみが乗る。
    #[test]
    fn high_contrast_never_reports_dark() {
        for is_dark in [false, true] {
            let hc = alternating_theme(ThemeConfig::default(), is_dark, true);
            assert!(
                !hc.is_dark(),
                "is_dark={is_dark}: ハイコントラストでは暗色化を配らない"
            );
            // 対照: 同じ設定でハイコントラストでなければ、設定どおりに返る。
            let plain = alternating_theme(ThemeConfig::default(), is_dark, false);
            assert_eq!(
                plain.is_dark(),
                is_dark,
                "is_dark={is_dark}: 通常時は設定どおり"
            );
        }
    }

    /// #1430 のテスト用に、OS の状態へ依存しない `Theme` を組む。
    ///
    /// `Theme::new` は `refresh_colors()` でシステムのハイコントラスト設定とダークモードを
    /// 読む。判定そのものを測りたいので、読み終えた値をここで決め打ちへ置き換える。
    fn alternating_theme(config: ThemeConfig, is_dark: bool, high_contrast: bool) -> Theme {
        let mut theme = Theme::new(&Some(config));
        theme.mode = if is_dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme.high_contrast = high_contrast;
        theme.colors = if high_contrast {
            ColorTokens::high_contrast(SystemColors {
                window: COLORREF(0x0000_0000),
                window_text: COLORREF(0x00FF_FFFF),
                highlight: COLORREF(0x00FF_FF00),
                highlight_text: COLORREF(0x0000_0000),
                gray_text: COLORREF(0x0080_8080),
                hotlight: COLORREF(0x0000_FFFF),
            })
        } else {
            ColorTokens::new(is_dark, AccentColors::DEFAULT)
        };
        theme
    }

    fn alternating_on() -> ThemeConfig {
        ThemeConfig {
            alternating_rows: true,
            ..Default::default()
        }
    }

    /// #1430: 既定はオフ。`[theme]` セクションごと無い config でも帯を敷かない。
    #[test]
    fn alternating_rows_are_off_until_asked_for() {
        assert_eq!(Theme::new(&None).alternating_row_fill(), None);
        assert_eq!(
            alternating_theme(ThemeConfig::default(), false, false).alternating_row_fill(),
            None
        );
    }

    /// #1430: オンならトークンからの導出色。**ライトは地より暗く・ダークは地より明るく**なる。
    ///
    /// 方向まで測るのは、下地をレイヤー色ではなく地（`base`）へ取り違えると、ライトで
    /// 「わずかに明るい」側の色が出てしまい、帯が消えるか逆向きになるため。
    #[test]
    fn the_derived_stripe_moves_away_from_the_list_background() {
        for is_dark in [false, true] {
            let theme = alternating_theme(alternating_on(), is_dark, false);
            let fill = theme.alternating_row_fill().expect("オンなら色が出る");
            assert_eq!(
                fill,
                theme.colors().list_alternating_fill,
                "is_dark={is_dark}: 導出色が使われていない"
            );

            let luminance = |c: COLORREF| {
                let (b, g, r) = ((c.0 >> 16) & 0xFF, (c.0 >> 8) & 0xFF, c.0 & 0xFF);
                r + g + b
            };
            let ground = luminance(theme.colors().layer_fill_default);
            let stripe = luminance(fill);
            assert_ne!(stripe, ground, "is_dark={is_dark}: 地と同色で帯が見えない");
            if is_dark {
                assert!(stripe > ground, "ダークは地よりわずかに明るく: {fill:?}");
            } else {
                assert!(stripe < ground, "ライトは地よりわずかに暗く: {fill:?}");
            }
        }
    }

    /// #1430: ハイコントラストでは設定に関わらず敷かない（#905 / #865 / #1429 と同じ判断）。
    /// 上書きの色を書いてあっても同じ——システムの想定外の色を混ぜない。
    #[test]
    fn high_contrast_never_stripes_even_when_a_color_is_pinned() {
        let config = ThemeConfig {
            alternating_rows: true,
            alternating_row_light: Some("#123456".into()),
            alternating_row_dark: Some("#654321".into()),
            ..Default::default()
        };
        for is_dark in [false, true] {
            assert_eq!(
                alternating_theme(config.clone(), is_dark, true).alternating_row_fill(),
                None,
                "is_dark={is_dark}"
            );
        }
    }

    /// #1430: 上書きはテーマごとに効き、書いていない側は導出色のまま。
    #[test]
    fn the_override_applies_to_the_theme_it_was_written_for() {
        let config = ThemeConfig {
            alternating_rows: true,
            alternating_row_light: Some("#123456".into()),
            ..Default::default()
        };
        let light = alternating_theme(config.clone(), false, false);
        assert_eq!(
            light.alternating_row_fill(),
            Some(color_tokens::to_colorref(0x123456))
        );
        let dark = alternating_theme(config, true, false);
        assert_eq!(
            dark.alternating_row_fill(),
            Some(dark.colors().list_alternating_fill),
            "ダーク側を書いていないので導出色のまま"
        );
    }

    /// #1430: 読めない綴りは**そのキーだけ**を捨てて導出色へ落ちる。
    ///
    /// 色を型で持つと綴り 1 つの誤りで `AppConfig` 全体のデシリアライズが失敗し、設定が
    /// まるごと既定へ戻る（`[file_colors]` と同じ理由）。落ち方は「帯が出ない」ではなく
    /// 「既定の帯が出る」であること。
    #[test]
    fn an_unreadable_color_falls_back_to_the_derived_stripe() {
        for spelling in ["", "#ABC", "#GGHHII", "123456789", "rebeccapurple"] {
            let theme = alternating_theme(
                ThemeConfig {
                    alternating_rows: true,
                    alternating_row_light: Some(spelling.into()),
                    ..Default::default()
                },
                false,
                false,
            );
            assert_eq!(
                theme.alternating_row_fill(),
                Some(theme.colors().list_alternating_fill),
                "{spelling:?} で導出色へ落ちていない"
            );
        }
    }

    /// #1430: 色だけ書いてもオンにはならない（スイッチは `alternating_rows` の 1 本）。
    #[test]
    fn pinning_a_color_does_not_switch_the_feature_on() {
        let theme = alternating_theme(
            ThemeConfig {
                alternating_row_light: Some("#123456".into()),
                alternating_row_dark: Some("#654321".into()),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(theme.alternating_row_fill(), None);
    }

    #[test]
    fn high_contrast_tab_colors_separate_the_selected_tab_from_the_rest() {
        // ハイコントラストでは地とコンテンツレイヤーが同色なので、選択タブを面で区別できないと
        // どのタブが選択中か分からなくなる（#905）。文字色も面に合わせて分かれること。
        let sys = SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        };
        let hc = TabColors::from_tokens(&ColorTokens::high_contrast(sys));
        assert_ne!(hc.tab_selected_bg, hc.tab_normal_bg);
        assert_ne!(hc.tab_selected_text_color, hc.tab_selected_bg);
        assert!(hc.high_contrast);

        // ライト/ダークでは選択タブの文字色は通常タブと同じ（見た目を変えない）。
        for is_dark in [false, true] {
            let t = TabColors::from_tokens(&ColorTokens::new(is_dark, AccentColors::DEFAULT));
            assert_eq!(t.tab_selected_text_color, t.tab_text_color);
            assert!(!t.high_contrast);
        }
    }

    /// 描画効果の設定（#1421）を `[theme]` から読み取る。`None`（セクションごと無い）は
    /// 既定の `ThemeConfig` と同じで、どちらも許可側。
    #[test]
    fn theme_reads_the_effect_settings_from_the_config() {
        use crate::domain::config::ThemeConfig;

        let auto = Theme::new(&None);
        assert!(auto.backdrop_allowed);
        assert!(auto.animations_allowed());

        let off = Theme::new(&Some(ThemeConfig {
            backdrop: "off".to_string(),
            animations: "off".to_string(),
            ..Default::default()
        }));
        assert!(!off.backdrop_allowed);
        assert!(!off.animations_allowed());
    }

    /// バックドロップを要求してよいかは、**手動設定とハイコントラストの両方**で落ちる。
    ///
    /// 実機の `apply_window_frame_attributes` とポップアップメニューの Acrylic はどちらも
    /// この 1 つの述語を見る（片方だけ直しても他方が緑にならないよう、判定を分けない）。
    #[test]
    fn either_the_setting_or_high_contrast_forbids_the_backdrop() {
        let mut theme = Theme::new(&None);

        for (allowed, high_contrast, expected) in [
            (true, false, true),
            (true, true, false),
            (false, false, false),
            (false, true, false),
        ] {
            theme.backdrop_allowed = allowed;
            theme.high_contrast = high_contrast;
            assert_eq!(
                theme.backdrop_requested(),
                expected,
                "設定={allowed} ハイコントラスト={high_contrast}"
            );
        }
    }
}
