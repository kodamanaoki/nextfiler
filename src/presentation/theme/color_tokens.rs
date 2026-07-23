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

/// アクセントを明度最大（HSV の V=100%）へ正規化し、白地へ `alpha`（0..=255）で薄めた
/// 「アクセントの淡色」を返す。Explorer ライトテーマのリスト選択 #CCE8FF / hover #E5F3FF は、
/// 既定アクセント #0078D4 に対しこの式（alpha 20% / 10%）で ±1/255 に一致する（#731 実測）。
const fn accent_wash(accent_rgb: u32, alpha: u32) -> u32 {
    let r = (accent_rgb >> 16) & 0xFF;
    let g = (accent_rgb >> 8) & 0xFF;
    let b = accent_rgb & 0xFF;
    let max = if r > g { r } else { g };
    let max = if max > b { max } else { b };
    if max == 0 {
        // 黒アクセント（実際には設定不可）は無彩色へ退避。
        return composite_rgb((alpha << 24) | 0x808080, 0xFFFFFF);
    }
    let scaled = ((r * 255 / max) << 16) | ((g * 255 / max) << 8) | (b * 255 / max);
    composite_rgb((alpha << 24) | scaled, 0xFFFFFF)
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
/// `TextFillColorDisabled` — 実行不能なコマンドのグリフ／文字（#677）。
const TEXT_DISABLED_LIGHT: u32 = 0x5C000000;
const TEXT_DISABLED_DARK: u32 = 0x5DFFFFFF;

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

// ---- Explorer 実測値（Issue #731, Win11 build 26200 の詳細ビューをピクセル実測）----
//
// Explorer のリスト選択表現は**テーマ非対称**: ライトはアクセント淡色、ダークは無彩色グレー。
// ライトの選択/hover は [`accent_wash`] でアクセントから導出する（既定アクセントで実測値と
// ±1/255 一致）。ダークの塗りはアクセントに依存しない固定値。
// 選択枠だけは両テーマともアクセント由来（ライト=accent / ダーク=light2）。

/// リスト選択（アクティブ）のライト塗りの合成率（20% ≒ Explorer 実測 #CCE8FF）。
const LIST_SELECTION_WASH_ALPHA: u32 = 51;
/// リスト hover のライト塗りの合成率（10% ≒ Explorer 実測 #E5F3FF）。
const LIST_HOVER_WASH_ALPHA: u32 = 26;
/// リスト選択（アクティブ）のダーク塗り。
const LIST_SELECTION_FILL_DARK: u32 = 0x505050;
/// リスト選択（非アクティブペイン）。
const LIST_SELECTION_INACTIVE_LIGHT: u32 = 0xD9D9D9;
const LIST_SELECTION_INACTIVE_DARK: u32 = 0x333333;
/// リスト hover のダーク塗り。
const LIST_HOVER_FILL_DARK: u32 = 0x4D4D4D;
/// キーボードフォーカス行の 1px 実線枠。
const FOCUS_STROKE_LIGHT: u32 = 0x000000;
const FOCUS_STROKE_DARK: u32 = 0xC3C3C3;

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
    /// 実行不能な要素のテキスト／グリフ（#677 コマンドバーの無効ボタン）。
    pub text_disabled: COLORREF,
    /// hover 背景。
    pub subtle_fill_secondary: COLORREF,
    /// pressed 背景。
    pub subtle_fill_tertiary: COLORREF,
    /// コントロールの枠線。
    pub control_stroke_default: COLORREF,
    /// コンテンツレイヤー（[`layer_fill_default`](Self::layer_fill_default)）の上に置く
    /// コントロールの枠線。入力欄のようにレイヤー色で塗った面を縁取るときは、地（base）へ
    /// 合成した [`control_stroke_default`](Self::control_stroke_default) では面に沈むため、
    /// 同じ半透明トークンをレイヤー色へ合成したこちらを使う（#903）。
    pub control_stroke_on_layer: COLORREF,
    /// 区切り線（ヘッダー下辺・列境界・タブ下辺）。
    pub divider_stroke_default: COLORREF,
    /// 破棄系の強調色。
    pub system_fill_critical: COLORREF,
    /// アクセント塗り（`AccentFillColorDefault`）。WinUI ではアクセントボタンの塗りと、
    /// リスト項目の**選択インジケーター**に使う。行全体の塗りには使わない。
    /// ライトは `AccentDark1`、ダークは `AccentLight2`。
    pub accent_fill_default: COLORREF,
    /// リスト選択行（アクティブペイン）の背景。Explorer 実測（#731）: ライトはアクセント淡色
    /// （既定アクセントで ≈#CCE8FF、アクセント変更に追従）、ダークは無彩色 #505050。
    /// 文字色は [`text_primary`](Self::text_primary) のまま変えない。
    pub selection_fill: COLORREF,
    /// 選択行に hover したときのリスト背景（#675）。[`selection_fill`](Self::selection_fill) へ
    /// `SubtleFillColorSecondary` を重ねた色。Explorer は選択と selected+hover を区別しない
    /// （実機実測）ため、WinUI の重ね方に倣った導出値であり実測値ではない。
    pub selection_hover_fill: COLORREF,
    /// リスト選択行（非アクティブペイン）の背景。ライト #D9D9D9 / ダーク #333333（Explorer 実測）。
    pub selection_fill_inactive: COLORREF,
    /// 非アクティブペインの選択行に hover したときの背景（#675）。
    /// [`selection_fill_inactive`](Self::selection_fill_inactive) へ hover のベールを重ねた色。
    pub selection_hover_fill_inactive: COLORREF,
    /// リスト選択行（アクティブペイン）の 1px 枠線。Explorer 実測: ライト=accent / ダーク=light2。
    pub selection_stroke: COLORREF,
    /// リスト hover 行の背景。ライトはアクセント淡色（≈#E5F3FF）/ ダーク #4D4D4D（Explorer 実測）。
    pub list_hover_fill: COLORREF,
    /// キーボードフォーカス行（カレント行）の 1px 実線枠。ライト黒 / ダーク #C3C3C3（Explorer 実測）。
    pub focus_stroke: COLORREF,
    /// ツリー（ナビゲーション相当）の選択・hover 背景。WinUI NavigationView 準拠の
    /// `SubtleFillColorSecondary` をコンテンツレイヤー上へ合成した控えめなグレー。
    /// Explorer のナビペインも同系の subtle 表現＋アクセントインジケーターのため現行を維持する。
    pub tree_selection_fill: COLORREF,
    /// 選択行に hover したときのツリー背景（#675）。[`tree_selection_fill`](Self::tree_selection_fill)
    /// へ `SubtleFillColorSecondary` をもう一段重ねた色。
    pub tree_selection_hover_fill: COLORREF,
    /// フォーカスなし（非アクティブペイン）のツリー選択行の背景。`SubtleFillColorTertiary` 相当。
    pub tree_selection_fill_inactive: COLORREF,
    /// 非アクティブペインのツリー選択行に hover したときの背景（#675）。
    pub tree_selection_hover_fill_inactive: COLORREF,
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

        let subtle_secondary = if is_dark {
            SUBTLE_SECONDARY_DARK
        } else {
            SUBTLE_SECONDARY_LIGHT
        };

        // selected+hover（#675）は、選択の面へ通常行と同じ hover のベール
        // （`SubtleFillColorSecondary`）を重ねて導出する。Explorer に実測対象が無いため
        // （実機は選択と selected+hover が同色）、WinUI の重ね方に倣った合成で決める。
        let selection_rgb = if is_dark {
            LIST_SELECTION_FILL_DARK
        } else {
            accent_wash(accent.accent, LIST_SELECTION_WASH_ALPHA)
        };
        let selection_inactive_rgb = if is_dark {
            LIST_SELECTION_INACTIVE_DARK
        } else {
            LIST_SELECTION_INACTIVE_LIGHT
        };
        let tree_selection_rgb = composite_rgb(subtle_secondary, layer_rgb);
        let tree_selection_inactive_rgb = composite_rgb(
            if is_dark {
                SUBTLE_TERTIARY_DARK
            } else {
                SUBTLE_TERTIARY_LIGHT
            },
            layer_rgb,
        );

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
            text_disabled: composite(
                if is_dark {
                    TEXT_DISABLED_DARK
                } else {
                    TEXT_DISABLED_LIGHT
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
            control_stroke_on_layer: composite(
                if is_dark {
                    CONTROL_STROKE_DARK
                } else {
                    CONTROL_STROKE_LIGHT
                },
                layer_rgb,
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
            // リスト選択・hover は Explorer 実測（#731）: ライトはアクセント淡色、ダークは無彩色。
            selection_fill: to_colorref(selection_rgb),
            selection_hover_fill: composite(subtle_secondary, selection_rgb),
            selection_fill_inactive: to_colorref(selection_inactive_rgb),
            selection_hover_fill_inactive: composite(subtle_secondary, selection_inactive_rgb),
            selection_stroke: to_colorref(if is_dark {
                accent.light2
            } else {
                accent.accent
            }),
            list_hover_fill: to_colorref(if is_dark {
                LIST_HOVER_FILL_DARK
            } else {
                accent_wash(accent.accent, LIST_HOVER_WASH_ALPHA)
            }),
            focus_stroke: to_colorref(if is_dark {
                FOCUS_STROKE_DARK
            } else {
                FOCUS_STROKE_LIGHT
            }),
            // ツリー選択はコンテンツレイヤーの上に載るため、subtle fill の下地もレイヤー色にする。
            tree_selection_fill: to_colorref(tree_selection_rgb),
            tree_selection_hover_fill: composite(subtle_secondary, tree_selection_rgb),
            tree_selection_fill_inactive: to_colorref(tree_selection_inactive_rgb),
            tree_selection_hover_fill_inactive: composite(
                subtle_secondary,
                tree_selection_inactive_rgb,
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
    fn control_stroke_reads_against_the_surface_it_sits_on() {
        // 同じ半透明の枠トークンでも、合成する下地が違えば別の実効色になる。レイヤー上の枠
        // （#903 のダイアログ入力欄）を地の上の枠で代用すると面に沈むことを固定する。
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.control_stroke_on_layer, t.control_stroke_default);
            // 枠は自分が縁取る面（レイヤー）から見分けが付かなければ意味がない。
            assert_ne!(t.control_stroke_on_layer, t.layer_fill_default);
        }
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
    fn list_selection_matches_explorer_measurements() {
        // Explorer 実測（#731, build 26200, 既定アクセント #0078D4）:
        // 選択 #CCE8FF / hover #E5F3FF / 非アクティブ #D9D9D9 / 枠 #0078D4。
        // アクセント淡色の導出値は実測と ±1/255（G チャンネルのみ）で一致する。
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        assert_eq!(light.selection_fill, to_colorref(0xCCE9FF));
        assert_eq!(light.list_hover_fill, to_colorref(0xE5F4FF));
        assert_eq!(light.selection_fill_inactive, to_colorref(0xD9D9D9));
        assert_eq!(
            light.selection_stroke,
            to_colorref(AccentColors::DEFAULT.accent)
        );
        assert_eq!(light.focus_stroke, to_colorref(0x000000));

        // ダークの塗りは無彩色固定、枠のみアクセント（light2）由来。
        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        assert_eq!(dark.selection_fill, to_colorref(0x505050));
        assert_eq!(dark.list_hover_fill, to_colorref(0x4D4D4D));
        assert_eq!(dark.selection_fill_inactive, to_colorref(0x333333));
        assert_eq!(
            dark.selection_stroke,
            to_colorref(AccentColors::DEFAULT.light2)
        );
        assert_eq!(dark.focus_stroke, to_colorref(0xC3C3C3));
    }

    #[test]
    fn light_selection_follows_accent_but_dark_fill_stays_neutral() {
        let custom = AccentColors {
            accent: 0xC30052,
            light2: 0xFF6FB6,
            ..AccentColors::DEFAULT
        };
        let light = ColorTokens::new(false, custom);
        let light_default = ColorTokens::new(false, AccentColors::DEFAULT);
        assert_ne!(light.selection_fill, light_default.selection_fill);
        assert_ne!(light.list_hover_fill, light_default.list_hover_fill);
        assert_eq!(light.selection_stroke, to_colorref(0xC30052));

        let dark = ColorTokens::new(true, custom);
        assert_eq!(dark.selection_fill, to_colorref(0x505050));
        assert_eq!(dark.selection_stroke, to_colorref(0xFF6FB6));
    }

    /// 0x00BBGGRR の COLORREF から輝度の目安（R+G+B）を出す。順序比較にのみ使う。
    fn brightness(c: COLORREF) -> u32 {
        (c.0 & 0xFF) + ((c.0 >> 8) & 0xFF) + ((c.0 >> 16) & 0xFF)
    }

    #[test]
    fn selected_hover_is_a_distinct_third_state() {
        // #675 の受け入れ条件: hover / selected / selected+hover が区別できること。
        // Explorer は selected と selected+hover を区別しない（実機実測）ため、これは
        // WinUI 準拠の導出値であって実測値ではない。
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.selection_hover_fill, t.selection_fill);
            assert_ne!(t.selection_hover_fill, t.list_hover_fill);
            assert_ne!(t.tree_selection_hover_fill, t.tree_selection_fill);
            // 非アクティブペインでも hover は効く。選択行だけ hover の死角にしない。
            assert_ne!(t.selection_hover_fill_inactive, t.selection_fill_inactive);
            assert_ne!(
                t.tree_selection_hover_fill_inactive,
                t.tree_selection_fill_inactive
            );
        }
    }

    #[test]
    fn selected_hover_stays_distinct_from_the_other_pane_state() {
        // アクティブ／非アクティブの区別は hover 中も保つ（hover でどちらか分からなくならない）。
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.selection_hover_fill, t.selection_hover_fill_inactive);
            assert_ne!(
                t.tree_selection_hover_fill,
                t.tree_selection_hover_fill_inactive
            );
        }
    }

    #[test]
    fn selected_hover_deepens_away_from_the_background() {
        // hover のベールはライトでは黒、ダークでは白。どちらも「選択より一段強い」向きへ
        // 動く（ライトは暗く、ダークは明るく）ことを固定する。
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        assert!(brightness(light.selection_hover_fill) < brightness(light.selection_fill));

        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        assert!(brightness(dark.selection_hover_fill) > brightness(dark.selection_fill));
    }

    #[test]
    fn selected_hover_composites_subtle_fill_over_the_selection() {
        // 導出式の実値を固定する: selection へ SubtleFillColorSecondary を 1 枚重ねた色。
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        assert_eq!(
            light.selection_hover_fill,
            composite(SUBTLE_SECONDARY_LIGHT, 0xCCE9FF)
        );

        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        assert_eq!(
            dark.selection_hover_fill,
            composite(SUBTLE_SECONDARY_DARK, LIST_SELECTION_FILL_DARK)
        );
    }

    #[test]
    fn tree_selection_stays_close_to_the_layer_it_sits_on() {
        // ツリー選択は「控えめなグレー面」であって、アクセント塗りではない。レイヤー背景から
        // わずかに持ち上がるだけで、アクセントとは無関係であることを固定する。
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.tree_selection_fill, t.accent_fill_default);
            assert_ne!(t.tree_selection_fill, t.layer_fill_default);
            assert_ne!(t.tree_selection_fill, t.tree_selection_fill_inactive);
        }
    }
}
