//! Fluent カラートークン。
//!
//! WinUI / WPF Fluent テーマの実値（AARRGGBB）を単一の構造体 [`ColorTokens`] に集約する。
//! GDI は半透明合成が高コストなので、半透明トークンは生成時に不透明な下地へ
//! 事前合成し、[`COLORREF`] として保持する。
//!
//! アクセント色は WinRT の `UISettings::GetColorValue` から取得する（[`system_accent`]）。
//! `DwmGetColorizationColor` はアクセントと一致しないため使わない。

use windows::Win32::Foundation::COLORREF;

// ============================================================
// 合成ヘルパー
// ============================================================

/// 1 チャンネル分のアルファ合成。`alpha` は 0..=255。
const fn blend_channel(fg: u32, alpha: u32, bg: u32) -> u32 {
    (fg * alpha + bg * (255 - alpha) + 127) / 255
}

/// `argb`（0xAARRGGBB）を不透明な `base_rgb`（0xRRGGBB）へ合成し、0xRRGGBB を返す。
const fn composite_rgb(argb: u32, base_rgb: u32) -> u32 {
    let a = (argb >> 24) & 0xFF;
    let r = blend_channel((argb >> 16) & 0xFF, a, (base_rgb >> 16) & 0xFF);
    let g = blend_channel((argb >> 8) & 0xFF, a, (base_rgb >> 8) & 0xFF);
    let b = blend_channel(argb & 0xFF, a, base_rgb & 0xFF);
    (r << 16) | (g << 8) | b
}

/// 0xRRGGBB を `COLORREF`（0x00BBGGRR）へ変換する。
const fn to_colorref(rgb: u32) -> COLORREF {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    COLORREF((b << 16) | (g << 8) | r)
}

/// `argb` を `base_rgb` へ合成して `COLORREF` を返す。
const fn composite(argb: u32, base_rgb: u32) -> COLORREF {
    to_colorref(composite_rgb(argb, base_rgb))
}

// ============================================================
// アクセントカラー
// ============================================================

/// システムアクセントカラーと、その明暗 6 段の派生色（すべて 0xRRGGBB）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentColors {
    pub dark3: u32,
    pub dark2: u32,
    pub dark1: u32,
    pub accent: u32,
    pub light1: u32,
    pub light2: u32,
    pub light3: u32,
}

impl AccentColors {
    /// Windows 11 の既定アクセント（#0078D4）。WinRT からの取得に失敗したときのフォールバック。
    pub const DEFAULT: Self = Self {
        dark3: 0x001A68,
        dark2: 0x003E92,
        dark1: 0x0067C0,
        accent: 0x0078D4,
        light1: 0x0091F8,
        light2: 0x4CC2FF,
        light3: 0x99EBFF,
    };
}

impl Default for AccentColors {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// システムのアクセントカラーを取得する。取得できない場合は [`AccentColors::DEFAULT`]。
///
/// Win32 プロセスからでも WinRT の `UISettings` は利用できる（UI スレッドは
/// `OleInitialize` 済みのため活性化に必要な COM アパートメントが立っている）。
pub fn system_accent() -> AccentColors {
    query_system_accent().unwrap_or(AccentColors::DEFAULT)
}

fn query_system_accent() -> windows::core::Result<AccentColors> {
    use windows::UI::ViewManagement::{UIColorType, UISettings};

    let settings = UISettings::new()?;
    let get = |kind| -> windows::core::Result<u32> {
        let c = settings.GetColorValue(kind)?;
        Ok(((c.R as u32) << 16) | ((c.G as u32) << 8) | c.B as u32)
    };

    Ok(AccentColors {
        dark3: get(UIColorType::AccentDark3)?,
        dark2: get(UIColorType::AccentDark2)?,
        dark1: get(UIColorType::AccentDark1)?,
        accent: get(UIColorType::Accent)?,
        light1: get(UIColorType::AccentLight1)?,
        light2: get(UIColorType::AccentLight2)?,
        light3: get(UIColorType::AccentLight3)?,
    })
}

// ============================================================
// トークン実値（AARRGGBB）
// ============================================================

/// `SolidBackgroundFillColorBase` — ウィンドウ最下層。半透明トークンの合成下地。
const BASE_LIGHT: u32 = 0xF3F3F3;
const BASE_DARK: u32 = 0x202020;

/// `LayerFillColorDefault` — コンテンツレイヤー。テキストはこの上に載る。
const LAYER_FILL_LIGHT: u32 = 0x80FFFFFF;
const LAYER_FILL_DARK: u32 = 0x4C3A3A3A;

const TEXT_PRIMARY_LIGHT: u32 = 0xE4000000;
const TEXT_PRIMARY_DARK: u32 = 0xFFFFFFFF;
const TEXT_SECONDARY_LIGHT: u32 = 0x9E000000;
const TEXT_SECONDARY_DARK: u32 = 0xC5FFFFFF;

/// `SubtleFillColorSecondary` — hover 背景。
const SUBTLE_SECONDARY_LIGHT: u32 = 0x09000000;
const SUBTLE_SECONDARY_DARK: u32 = 0x0FFFFFFF;
/// `SubtleFillColorTertiary` — pressed 背景。
const SUBTLE_TERTIARY_LIGHT: u32 = 0x06000000;
const SUBTLE_TERTIARY_DARK: u32 = 0x0AFFFFFF;

const CONTROL_STROKE_LIGHT: u32 = 0x0F000000;
const CONTROL_STROKE_DARK: u32 = 0x12FFFFFF;
const DIVIDER_STROKE_LIGHT: u32 = 0x0F000000;
const DIVIDER_STROKE_DARK: u32 = 0x15FFFFFF;

/// `SystemFillColorCritical` — 破棄系の強調（タブのクローズボタン hover）。
const SYSTEM_FILL_CRITICAL_LIGHT: u32 = 0xC42B1C;
const SYSTEM_FILL_CRITICAL_DARK: u32 = 0xFF99A4;

// ============================================================
// ColorTokens
// ============================================================

/// ライト / ダークいずれか一方の、事前合成済みカラートークン一式。
///
/// アプリ内の描画色はすべてここから導出する。各コンポーネントが持つ配色構造体
/// （`Palette` / `TabColors`）はこのトークンの薄い導出ビューにすぎない。
#[derive(Debug, Clone, Copy)]
pub struct ColorTokens {
    /// ウィンドウ最下層の背景。
    pub solid_background_base: COLORREF,
    /// コンテンツレイヤーの背景（リスト本体・選択中タブなど）。
    pub layer_fill_default: COLORREF,
    /// 主要テキスト。
    pub text_primary: COLORREF,
    /// 補助テキスト。
    pub text_secondary: COLORREF,
    /// hover 背景。
    pub subtle_fill_secondary: COLORREF,
    /// pressed 背景。
    pub subtle_fill_tertiary: COLORREF,
    /// コントロールの枠線。
    pub control_stroke_default: COLORREF,
    /// 区切り線（ヘッダー下辺・列境界・タブ下辺）。
    pub divider_stroke_default: COLORREF,
    /// 破棄系の強調色。
    pub system_fill_critical: COLORREF,
    /// アクセント塗り（`AccentFillColorDefault`）。WinUI ではアクセントボタンの塗りと、
    /// リスト項目の**選択インジケーター**に使う。行全体の塗りには使わない。
    /// ライトは `AccentDark1`、ダークは `AccentLight2`。
    pub accent_fill_default: COLORREF,
    /// 選択行の背景。`SubtleFillColorSecondary` をコンテンツレイヤー上へ合成した控えめなグレー。
    /// WinUI の `ListViewItemBackgroundSelected` 相当で、文字色は [`text_primary`](Self::text_primary)
    /// のまま変えない。
    pub selection_fill: COLORREF,
    /// フォーカスなし（非アクティブペイン）の選択行の背景。`SubtleFillColorTertiary` 相当でより淡い。
    pub selection_fill_inactive: COLORREF,
    /// 取得済みのシステムアクセント 7 色。派生色が必要な後続コンポーネント向け。
    pub accent: AccentColors,
}

impl Default for ColorTokens {
    fn default() -> Self {
        Self::new(false, AccentColors::DEFAULT)
    }
}

impl ColorTokens {
    /// モードとアクセントからトークンを組み立てる。半透明値はここで合成し切る。
    pub fn new(is_dark: bool, accent: AccentColors) -> Self {
        let base = if is_dark { BASE_DARK } else { BASE_LIGHT };

        // テキストはコンテンツレイヤーの上に載るため、レイヤー合成後の色を下地にする。
        let layer_rgb = composite_rgb(
            if is_dark {
                LAYER_FILL_DARK
            } else {
                LAYER_FILL_LIGHT
            },
            base,
        );

        let accent_fill_rgb = if is_dark { accent.light2 } else { accent.dark1 };

        Self {
            solid_background_base: to_colorref(base),
            layer_fill_default: to_colorref(layer_rgb),
            text_primary: composite(
                if is_dark {
                    TEXT_PRIMARY_DARK
                } else {
                    TEXT_PRIMARY_LIGHT
                },
                layer_rgb,
            ),
            text_secondary: composite(
                if is_dark {
                    TEXT_SECONDARY_DARK
                } else {
                    TEXT_SECONDARY_LIGHT
                },
                layer_rgb,
            ),
            subtle_fill_secondary: composite(
                if is_dark {
                    SUBTLE_SECONDARY_DARK
                } else {
                    SUBTLE_SECONDARY_LIGHT
                },
                base,
            ),
            subtle_fill_tertiary: composite(
                if is_dark {
                    SUBTLE_TERTIARY_DARK
                } else {
                    SUBTLE_TERTIARY_LIGHT
                },
                base,
            ),
            control_stroke_default: composite(
                if is_dark {
                    CONTROL_STROKE_DARK
                } else {
                    CONTROL_STROKE_LIGHT
                },
                base,
            ),
            divider_stroke_default: composite(
                if is_dark {
                    DIVIDER_STROKE_DARK
                } else {
                    DIVIDER_STROKE_LIGHT
                },
                base,
            ),
            system_fill_critical: to_colorref(if is_dark {
                SYSTEM_FILL_CRITICAL_DARK
            } else {
                SYSTEM_FILL_CRITICAL_LIGHT
            }),
            accent_fill_default: to_colorref(accent_fill_rgb),
            // 選択行はコンテンツレイヤーの上に載るため、subtle fill の下地もレイヤー色にする。
            selection_fill: composite(
                if is_dark {
                    SUBTLE_SECONDARY_DARK
                } else {
                    SUBTLE_SECONDARY_LIGHT
                },
                layer_rgb,
            ),
            selection_fill_inactive: composite(
                if is_dark {
                    SUBTLE_TERTIARY_DARK
                } else {
                    SUBTLE_TERTIARY_LIGHT
                },
                layer_rgb,
            ),
            accent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_matches_reference_values() {
        // Issue #671 に記載の実効色。ライト hover ≈ #EAEAEA / ダーク hover ≈ #2D2D2D。
        assert_eq!(
            composite(SUBTLE_SECONDARY_LIGHT, BASE_LIGHT),
            to_colorref(0xEAEAEA)
        );
        assert_eq!(
            composite(SUBTLE_SECONDARY_DARK, BASE_DARK),
            to_colorref(0x2D2D2D)
        );
    }

    #[test]
    fn opaque_token_passes_through_unchanged() {
        assert_eq!(composite_rgb(0xFF123456, 0xFFFFFF), 0x123456);
    }

    #[test]
    fn fully_transparent_token_yields_base() {
        assert_eq!(composite_rgb(0x00FFFFFF, 0x123456), 0x123456);
    }

    #[test]
    fn colorref_is_bgr_ordered() {
        // COLORREF は 0x00BBGGRR。
        assert_eq!(to_colorref(0x112233), COLORREF(0x00_33_22_11));
    }

    #[test]
    fn accent_fill_follows_mode() {
        let accent = AccentColors::DEFAULT;
        assert_eq!(
            ColorTokens::new(false, accent).accent_fill_default,
            to_colorref(accent.dark1)
        );
        assert_eq!(
            ColorTokens::new(true, accent).accent_fill_default,
            to_colorref(accent.light2)
        );
    }

    #[test]
    fn selection_fill_stays_close_to_the_layer_it_sits_on() {
        // 選択行は「控えめなグレー面」であって、アクセント塗りではない。レイヤー背景から
        // わずかに持ち上がるだけで、アクセントとは無関係であることを固定する。
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.selection_fill, t.accent_fill_default);
            assert_ne!(t.selection_fill, t.layer_fill_default);
            assert_ne!(t.selection_fill, t.selection_fill_inactive);
        }
    }
}
