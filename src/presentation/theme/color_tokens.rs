//! Fluent カラートークン。
//!
//! WinUI / WPF Fluent テーマの実値（AARRGGBB）を単一の構造体 [`ColorTokens`] に集約する。
//! GDI は半透明合成が高コストなので、半透明トークンは生成時に不透明な下地へ
//! 事前合成し、[`COLORREF`] として保持する。
//!
//! アクセント色は WinRT の `UISettings::GetColorValue` から取得する（[`system_accent`]）。
//! `DwmGetColorizationColor` はアクセントと一致しないため使わない。
//!
//! # ハイコントラスト（#905）
//!
//! ハイコントラストが有効なときは Fluent の実値も合成もいっさい使わず、
//! [`ColorTokens::high_contrast`] が [`SystemColors`]（`GetSysColor` の写し）だけからトークンを
//! 組み立てる。半透明の重ねは「淡い面」を作るための道具なので、コントラストを保証したい
//! ハイコントラストでは経路ごと通さない。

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

/// 設定ファイルに書かれた `"#RRGGBB"` / `"RRGGBB"` を 0xRRGGBB へ解釈する。読めなければ `None`。
///
/// **設定由来の色を受ける口はここ 1 か所にする。** 拡張子別の色分け（#865）と交互行色（#1430）が
/// 同じ綴りを受け付けるのは利用者から見て当然だが、解釈器を各所に置くと受け付ける形が少しずつ
/// ずれていく（`effect_allowed` の綴りを 1 か所に閉じているのと同じ理由）。
///
/// 色を `u32` の文字列として持ち、読めない 1 行だけを捨てるのは、型で持つと値 1 つの誤りで
/// `AppConfig` 全体のデシリアライズが失敗して**設定がまるごと既定へ戻る**ため。
pub fn parse_hex_rgb(text: &str) -> Option<u32> {
    let body = text.trim().trim_start_matches('#');
    if body.len() != 6 || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(body, 16).ok()
}

/// 0xRRGGBB を `COLORREF`（0x00BBGGRR）へ変換する。
pub const fn to_colorref(rgb: u32) -> COLORREF {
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
///
/// 白地を薄く染める力は「白からどれだけ引けるか」＝正規化後の**最暗チャンネルの深さ**で決まる。
/// 彩度の低いアクセントは正規化で白へ寄り、無彩色（灰・白）はちょうど #FFFFFF になるので、
/// そのまま薄めても白のまま——**選択も hover も塗った痕跡が残らない**。染める色味が足りない分は
/// [`WASH_DARKEST_CHANNEL_CAP`] で明度へ振り替える。
const fn accent_wash(accent_rgb: u32, alpha: u32) -> u32 {
    let r = (accent_rgb >> 16) & 0xFF;
    let g = (accent_rgb >> 8) & 0xFF;
    let b = accent_rgb & 0xFF;
    let max = if r > g { r } else { g };
    let max = if max > b { max } else { b };
    // 黒アクセント（実際には設定不可）は正規化の分母が無い。色味ゼロという意味では無彩色と
    // 同じなので白へ読み替え、下限の振り替えに任せる（結果は灰アクセントと同じ淡色）。
    let (r, g, b, max) = if max == 0 {
        (0xFF, 0xFF, 0xFF, 0xFF)
    } else {
        (r, g, b, max)
    };
    let (r, g, b) = (r * 255 / max, g * 255 / max, b * 255 / max);
    let min = if r < g { r } else { g };
    let min = if min < b { min } else { b };
    // 全チャンネルから一律に引くので、チャンネル間の差＝色味はそのまま残る。
    let dim = min.saturating_sub(WASH_DARKEST_CHANNEL_CAP);
    let scaled = ((r - dim) << 16) | ((g - dim) << 8) | (b - dim);
    composite_rgb((alpha << 24) | scaled, 0xFFFFFF)
}

/// [`accent_wash`] の正規化後、最暗チャンネルに許す上限（40%）。超えた分は全チャンネルから
/// 一律に引き、白へ潰れたぶんの色味を明度で補う。
///
/// **動くのは正規化後の最暗チャンネル（元色の `min / max` × 255）がこの上限を超えるアクセント**
/// ＝ HSV 彩度 `S = 1 - min / max` が **60% を割る**側で、無彩色（S = 0%）はその極。
/// **「無彩色だけの話」ではない**——S が 60% を割れば色味を持つアクセントも動く（S = 50% の
/// #8080FF はライト hover が #F2F2FF → #EFEFFC、S = 17% の #69797E は #FBFEFF → #EFF3F4）。
/// S が 60% 以上なら 1 bit も動かない（既定 #0078D4 は S = 100% で正規化後の最暗 0、赤
/// #D13438 は S = 75% で 63、#C30052 は S = 100% で 0、境界ちょうどの #6666FF は S = 60% で
/// 102＝上限と同値なので引かれない）。
///
/// 値は「無彩色アクセントのライト hover が地 #F9F9F9 から彩度のあるアクセントと同程度
/// （|ΔR|+|ΔG|+|ΔB| で 30。既定 31 / 赤 33）離れ、かつ選択（#E0E0E0）が非アクティブ塗り
/// [`LIST_SELECTION_INACTIVE_LIGHT`] と潰れない」ところから採った。
///
/// **無彩色では「選択 + hover」#D8D8D8 が非アクティブ塗り #D9D9D9 の隣（距離 3）に着く。**
/// これは上限では解けない。上げれば選択が地へ寄って見えなくなり（0x80 で選択の距離 57・
/// 0x50 では選択自身が非アクティブと距離 9）、非アクティブ塗りの**下**へ確実に抜けるまで
/// 下げると（0x20 で「選択 + hover」の距離 42）今度は hover 51 / 選択 117 になって、
/// 彩度のあるアクセント（31 / 67）と強さが揃わなくなる。#D9D9D9 はアクセント非依存の
/// Explorer 実測値（#731）なので、無彩色では「地 249 〜 非アクティブ 217」の狭い帯に
/// hover・選択・選択 + hover を並べるほかない。詰めきれないものとして
/// [`tests::an_achromatic_accent_still_paints_a_visible_hover_and_selection`] が値ごと固定する。
const WASH_DARKEST_CHANNEL_CAP: u32 = 0x66;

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
// システム色（ハイコントラスト用）
// ============================================================

/// ハイコントラストのパレット元になるシステム色一式（#905）。
///
/// [`ColorTokens::high_contrast`] を `GetSysColor` から切り離して**純関数**に保つための入力。
/// これによりハイコントラストでない開発機／CI でも、任意の配色を与えて導出規則を検証できる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemColors {
    /// `COLOR_WINDOW` — ウィンドウ／コンテンツの地。
    pub window: COLORREF,
    /// `COLOR_WINDOWTEXT` — 地の上の文字・線。
    pub window_text: COLORREF,
    /// `COLOR_HIGHLIGHT` — 選択面。
    pub highlight: COLORREF,
    /// `COLOR_HIGHLIGHTTEXT` — 選択面の上の文字。
    pub highlight_text: COLORREF,
    /// `COLOR_GRAYTEXT` — 無効な要素の文字。
    pub gray_text: COLORREF,
    /// `COLOR_HOTLIGHT` — hover（ホット）の強調。
    pub hotlight: COLORREF,
}

impl SystemColors {
    /// 現在のシステム色を読む。
    pub fn query() -> Self {
        use windows::Win32::Graphics::Gdi::{
            COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW,
            COLOR_WINDOWTEXT, GetSysColor,
        };
        // SAFETY: `GetSysColor` は有効なシステム色インデックスを取り、失敗しない。
        let sys = |i| COLORREF(unsafe { GetSysColor(i) });
        Self {
            window: sys(COLOR_WINDOW),
            window_text: sys(COLOR_WINDOWTEXT),
            highlight: sys(COLOR_HIGHLIGHT),
            highlight_text: sys(COLOR_HIGHLIGHTTEXT),
            gray_text: sys(COLOR_GRAYTEXT),
            hotlight: sys(COLOR_HOTLIGHT),
        }
    }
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

/// `CardBackgroundFillColorDefault` — カードの面（#681）。WinUI の実値。
/// レイヤーではなく**ウィンドウの地**（`SolidBackgroundFillColorBase`）へ合成する
/// （カードはコンテンツレイヤーの上に浮くのではなく、ページの地の上に置かれる面）。
const CARD_FILL_LIGHT: u32 = 0xB3FFFFFF;
const CARD_FILL_DARK: u32 = 0x0DFFFFFF;
/// `CardBackgroundFillColorSecondary` — カードの hover 面（#681）。
const CARD_FILL_SECONDARY_LIGHT: u32 = 0x80F6F6F6;
const CARD_FILL_SECONDARY_DARK: u32 = 0x08FFFFFF;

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

// ---- `SystemFillColor*` — 状態を色で示す 4 色（WinUI の InfoBar / InfoBadge と同じ用途）----
//
// トーストの種別アクセント（#1108）はこの 4 色から採る。ライトだけでなくダークの対を持つ
// のが要点で、ライト向けの濃い色を暗い地へそのまま置くと沈む。

/// `SystemFillColorCritical` — 破棄・失敗の強調（タブのクローズボタン hover、Error トースト）。
const SYSTEM_FILL_CRITICAL_LIGHT: u32 = 0xC42B1C;
const SYSTEM_FILL_CRITICAL_DARK: u32 = 0xFF99A4;
/// `SystemFillColorSuccess` — 成功の強調（Success トースト）。
const SYSTEM_FILL_SUCCESS_LIGHT: u32 = 0x0F7B0F;
const SYSTEM_FILL_SUCCESS_DARK: u32 = 0x6CCB5F;
/// `SystemFillColorCaution` — 注意の強調（Warning トースト）。
const SYSTEM_FILL_CAUTION_LIGHT: u32 = 0x9D5D00;
const SYSTEM_FILL_CAUTION_DARK: u32 = 0xFCE100;
/// `SystemFillColorAttention` — 情報の強調（Info トースト）。
const SYSTEM_FILL_ATTENTION_LIGHT: u32 = 0x005FB8;
const SYSTEM_FILL_ATTENTION_DARK: u32 = 0x60CDFF;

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
/// ヘッダーの入力欄（アドレスバー・DriveBar, #2609）の面。編集モードで表に出るシステム
/// COMBOBOX のテーマが描く面に合わせる（144dpi の画面 BitBlt で実測）: ライトは既定テーマの
/// `#FFFFFF`、ダークは `DarkMode_CFD` テーマの `#383838`。自前描画の島をこれとそろえないと、
/// パンくず ⇄ 編集の切り替えで面の色が跳ぶ（COMBOBOX の EDIT 外周 2px はテーマが塗り、
/// `WM_CTLCOLOR*` では変えられない）。
const INPUT_FIELD_FILL_LIGHT: u32 = 0xFFFFFF;
const INPUT_FIELD_FILL_DARK: u32 = 0x383838;

/// インクリメンタルサーチの一致範囲を塗る不透明マーカー色（#1469）。文字色は変えず、この上に
/// 通常どおり文字を描く。ライトは淡黄、ダークは白文字でも読める暗い琥珀。
const SEARCH_MATCH_FILL_LIGHT: u32 = 0xFFE27A;
const SEARCH_MATCH_FILL_DARK: u32 = 0x6E5600;

/// インクリメンタルサーチの一致位置マーカー色（#2294）。一覧右端の細い帯へ点として描く
/// だけなので、[`SEARCH_MATCH_FILL_LIGHT`] / [`SEARCH_MATCH_FILL_DARK`]（行の背面を塗る面積が
/// 広い）より濃い色にして、細くても視認できるようにする。
const SEARCH_MARKER_FILL_LIGHT: u32 = 0xC98A00;
const SEARCH_MARKER_FILL_DARK: u32 = 0xE0A800;

// ============================================================
// ColorTokens
// ============================================================

/// ライト / ダークいずれか一方の、事前合成済みカラートークン一式。
///
/// アプリ内の描画色はすべてここから導出する。各コンポーネントが持つ配色構造体
/// （`Palette` / `TabColors`）はこのトークンの薄い導出ビューにすぎない。
#[derive(Debug, Clone, Copy)]
pub struct ColorTokens {
    /// ハイコントラストのパレットか（#905）。真のとき、描画側は角丸・Mica・hover の淡色
    /// バックプレートといった装飾を落とす（[`ColorTokens::high_contrast`] 参照）。
    pub high_contrast: bool,
    /// ウィンドウ最下層の背景。
    pub solid_background_base: COLORREF,
    /// コンテンツレイヤーの背景（リスト本体・選択中タブなど）。
    pub layer_fill_default: COLORREF,
    /// カードの面（`CardBackgroundFillColorDefault`, #681）。ホーム画面のドライブ／ピン留め／
    /// 最近のカードの塗り。ハイコントラストでは面を作らず地と同色になる（枠だけで見せる）。
    pub card_fill_default: COLORREF,
    /// カードに hover したときの面（`CardBackgroundFillColorSecondary`, #681）。
    pub card_fill_secondary: COLORREF,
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
    /// ヘッダーの入力欄（アドレスバーのパンくず・編集時の EDIT・DriveBar, #2609）の面。
    /// 編集モードのシステム COMBOBOX の面と同じ値で、3 か所がこの 1 本を共有する。
    pub input_field_fill: COLORREF,
    /// 入力欄の上の hover（パンくずのセグメント・DriveBar の島）。[`subtle_fill_secondary`]
    /// と同じ半透明値を、地（base）でなく [`input_field_fill`] の上へ合成したもの。地へ合成済みの
    /// 値をそのまま島へ載せると、ダークでは島（#383838）より暗い穴になり hover の向きが反転する。
    ///
    /// [`subtle_fill_secondary`]: Self::subtle_fill_secondary
    /// [`input_field_fill`]: Self::input_field_fill
    pub input_field_hover_fill: COLORREF,
    /// 入力欄の上の押下（パンくずのセグメント）。`SubtleFillColorTertiary` を
    /// [`input_field_fill`](Self::input_field_fill) の上へ合成したもの。
    pub input_field_pressed_fill: COLORREF,
    /// 破棄・失敗の強調色（`SystemFillColorCritical`）。
    pub system_fill_critical: COLORREF,
    /// 成功の強調色（`SystemFillColorSuccess`）。
    pub system_fill_success: COLORREF,
    /// 注意の強調色（`SystemFillColorCaution`）。
    pub system_fill_caution: COLORREF,
    /// 情報の強調色（`SystemFillColorAttention`）。
    pub system_fill_attention: COLORREF,
    /// アクセント塗り（`AccentFillColorDefault`）。WinUI ではアクセントボタンの塗りと、
    /// リスト項目の**選択インジケーター**に使う。行全体の塗りには使わない。
    /// ライトは `AccentDark1`、ダークは `AccentLight2`。
    pub accent_fill_default: COLORREF,
    /// リスト選択行（アクティブペイン）の背景。Explorer 実測（#731）: ライトはアクセント淡色
    /// （既定アクセントで ≈#CCE8FF、アクセント変更に追従）、ダークは無彩色 #505050。
    /// 文字色は [`text_primary`](Self::text_primary) のまま変えない。
    pub selection_fill: COLORREF,
    /// 選択行（リスト・ツリー共通）の**文字色**。
    ///
    /// ライト／ダークでは選択で文字色を変えない（Explorer 実測, #731）ため
    /// [`text_primary`](Self::text_primary) と同値になる。ハイコントラストでは選択面が
    /// `COLOR_HIGHLIGHT` になるので、その上で読める `COLOR_HIGHLIGHTTEXT` を入れる。
    pub selection_text: COLORREF,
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
    /// 交互行色（#1430）で 1 行おきに敷く帯の色。詳細表示のオプトイン設定でのみ使う。
    ///
    /// コンテンツレイヤー（[`layer_fill_default`](Self::layer_fill_default)）へ
    /// `SubtleFillColorSecondary` を 1 枚重ねた色で、**ライトはわずかに暗く・ダークはわずかに
    /// 明るく**なる（同じトークンがライトでは黒・ダークでは白の薄膜だから、方向は自動で反転する）。
    /// 下地をレイヤー色にするのは [`control_stroke_on_layer`](Self::control_stroke_on_layer) と
    /// 同じ理由——地（base）へ合成した [`subtle_fill_secondary`](Self::subtle_fill_secondary) は
    /// 一覧の面の上では色が合わない。
    ///
    /// hover（[`list_hover_fill`](Self::list_hover_fill)）より必ず弱い。帯は「行の位置を追う
    /// 補助線」で、hover と選択はその上に載る状態表示だから、逆転すると状態が読めなくなる。
    pub list_alternating_fill: COLORREF,
    /// キーボードフォーカス行（カレント行）の 1px 実線枠。ライト黒 / ダーク #C3C3C3（Explorer 実測）。
    pub focus_stroke: COLORREF,
    /// hover を**枠**で示すときの線色（#905）。ハイコントラストでは hover の淡色バックプレートを
    /// 敷けない（面を塗ると前景色を差し替えられない箇所でコントラストが崩れる）ため、塗りの
    /// 代わりにこの色の 1px 枠を描く。ハイコントラストでない配色では使わない。
    pub hover_stroke: COLORREF,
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
    /// インクリメンタルサーチの一致範囲を塗るマーカー色（#1469）。文字色は変えず、この上に
    /// 通常どおり文字を描く。ハイコントラストでは使わず、代わりに一致範囲の下線で示す。
    pub search_match_fill: COLORREF,
    /// インクリメンタルサーチの一致位置マーカー（#2294）。一覧右端の帯に一致行の位置を
    /// 示す細い目印の色。[`search_match_fill`](Self::search_match_fill) より濃い。
    pub search_marker_fill: COLORREF,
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
        let input_field_rgb = if is_dark {
            INPUT_FIELD_FILL_DARK
        } else {
            INPUT_FIELD_FILL_LIGHT
        };
        let tree_selection_inactive_rgb = composite_rgb(
            if is_dark {
                SUBTLE_TERTIARY_DARK
            } else {
                SUBTLE_TERTIARY_LIGHT
            },
            layer_rgb,
        );

        // 選択の文字色とフォーカス枠は下でもう一度使うため先に決める。
        let text_primary = composite(
            if is_dark {
                TEXT_PRIMARY_DARK
            } else {
                TEXT_PRIMARY_LIGHT
            },
            layer_rgb,
        );
        let focus_stroke = to_colorref(if is_dark {
            FOCUS_STROKE_DARK
        } else {
            FOCUS_STROKE_LIGHT
        });

        Self {
            high_contrast: false,
            solid_background_base: to_colorref(base),
            layer_fill_default: to_colorref(layer_rgb),
            card_fill_default: composite(
                if is_dark {
                    CARD_FILL_DARK
                } else {
                    CARD_FILL_LIGHT
                },
                base,
            ),
            card_fill_secondary: composite(
                if is_dark {
                    CARD_FILL_SECONDARY_DARK
                } else {
                    CARD_FILL_SECONDARY_LIGHT
                },
                base,
            ),
            text_primary,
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
            system_fill_success: to_colorref(if is_dark {
                SYSTEM_FILL_SUCCESS_DARK
            } else {
                SYSTEM_FILL_SUCCESS_LIGHT
            }),
            system_fill_caution: to_colorref(if is_dark {
                SYSTEM_FILL_CAUTION_DARK
            } else {
                SYSTEM_FILL_CAUTION_LIGHT
            }),
            system_fill_attention: to_colorref(if is_dark {
                SYSTEM_FILL_ATTENTION_DARK
            } else {
                SYSTEM_FILL_ATTENTION_LIGHT
            }),
            accent_fill_default: to_colorref(accent_fill_rgb),
            // リスト選択・hover は Explorer 実測（#731）: ライトはアクセント淡色、ダークは無彩色。
            selection_fill: to_colorref(selection_rgb),
            // ライト／ダークは選択しても文字色を変えない（Explorer 実測, #731）。
            selection_text: text_primary,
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
            // 交互行色（#1430）。ツリー選択と同じく一覧の面の上に載るので、下地はレイヤー色。
            list_alternating_fill: composite(subtle_secondary, layer_rgb),
            focus_stroke,
            input_field_fill: to_colorref(input_field_rgb),
            input_field_hover_fill: composite(subtle_secondary, input_field_rgb),
            input_field_pressed_fill: composite(
                if is_dark {
                    SUBTLE_TERTIARY_DARK
                } else {
                    SUBTLE_TERTIARY_LIGHT
                },
                input_field_rgb,
            ),
            // hover は淡色バックプレートで示すので枠線は使わない。ハイコントラストで初めて
            // 意味を持つトークンなので、ここではフォーカス枠と同値の無害な値を入れておく。
            hover_stroke: focus_stroke,
            // ツリー選択はコンテンツレイヤーの上に載るため、subtle fill の下地もレイヤー色にする。
            tree_selection_fill: to_colorref(tree_selection_rgb),
            tree_selection_hover_fill: composite(subtle_secondary, tree_selection_rgb),
            tree_selection_fill_inactive: to_colorref(tree_selection_inactive_rgb),
            tree_selection_hover_fill_inactive: composite(
                subtle_secondary,
                tree_selection_inactive_rgb,
            ),
            accent,
            search_match_fill: to_colorref(if is_dark {
                SEARCH_MATCH_FILL_DARK
            } else {
                SEARCH_MATCH_FILL_LIGHT
            }),
            search_marker_fill: to_colorref(if is_dark {
                SEARCH_MARKER_FILL_DARK
            } else {
                SEARCH_MARKER_FILL_LIGHT
            }),
        }
    }

    /// ハイコントラスト時のトークンを [`SystemColors`] だけから組み立てる（#905）。
    ///
    /// 規則はひとつ、**合成をしない**こと。淡色・ベール・アクセント淡色はすべてコントラストを
    /// 下げる方向の道具なので、ここでは面はシステム色そのまま、線は `COLOR_WINDOWTEXT`、
    /// 選択は `COLOR_HIGHLIGHT` ＋ `COLOR_HIGHLIGHTTEXT` で固定する。
    ///
    /// hover の面は**地と同色**に潰してある。ハイコントラストでは hover を面で示さず
    /// [`hover_stroke`](Self::hover_stroke) の枠で描くのが本 Issue の方針で、この値を塗りへ使う
    /// 描画箇所が残っていても「装飾が出ない」側へ倒れるようにするための保険でもある。
    ///
    /// 選択はアクティブ／非アクティブペインを区別しない。ハイコントラストの配色は
    /// 「見える／見えない」の 2 値で組まれていて、淡くした中間色を作れないため。
    pub fn high_contrast(sys: SystemColors) -> Self {
        Self {
            high_contrast: true,
            solid_background_base: sys.window,
            layer_fill_default: sys.window,
            // カードの面も地と同色に潰す（#681）。ハイコントラストではカードを面の濃淡で
            // 示さず、枠（`control_stroke_default` = `COLOR_WINDOWTEXT`）だけで見せる。
            // hover も同じ規則で、面ではなく `hover_stroke` の枠で描く。
            card_fill_default: sys.window,
            card_fill_secondary: sys.window,
            text_primary: sys.window_text,
            // 補助テキストも弱めない（弱めた瞬間にハイコントラストの意味が消える）。
            text_secondary: sys.window_text,
            text_disabled: sys.gray_text,
            subtle_fill_secondary: sys.window,
            subtle_fill_tertiary: sys.window,
            control_stroke_default: sys.window_text,
            control_stroke_on_layer: sys.window_text,
            divider_stroke_default: sys.window_text,
            // 状態を示す 4 色は区別が付かなくなる。ハイコントラストの配色は「見える／見えない」の
            // 2 値で組まれていて、4 種を塗り分ける中間色が無いため。使う側（トーストの種別
            // アクセント, #1108）はハイコントラストでは色をやめ、種別グリフの**形**で区別する。
            // ここは 4 本とも `COLOR_HOTLIGHT` に潰し、色で分けようとしても分かれない側へ倒す。
            system_fill_critical: sys.hotlight,
            system_fill_success: sys.hotlight,
            system_fill_caution: sys.hotlight,
            system_fill_attention: sys.hotlight,
            accent_fill_default: sys.highlight,
            selection_fill: sys.highlight,
            selection_text: sys.highlight_text,
            selection_hover_fill: sys.highlight,
            selection_fill_inactive: sys.highlight,
            selection_hover_fill_inactive: sys.highlight,
            // 選択面の上に引く枠なので、面ではなく面の文字色から見分けが付く色を採る。
            selection_stroke: sys.highlight_text,
            list_hover_fill: sys.window,
            // 交互行色（#1430）はハイコントラストでは描かない（`Theme::alternating_row_fill` が
            // `None` を返す）。ここは hover の面と同じく地と同色＝塗っても何も出ない値を置く。
            list_alternating_fill: sys.window,
            focus_stroke: sys.window_text,
            // 編集時の COMBOBOX はハイコントラストでシステム色の `COLOR_WINDOW` で描かれる。
            input_field_fill: sys.window,
            // hover／押下は面でなく枠で示す（#905）ので、面は地のまま。
            input_field_hover_fill: sys.window,
            input_field_pressed_fill: sys.window,
            hover_stroke: sys.hotlight,
            tree_selection_fill: sys.highlight,
            tree_selection_hover_fill: sys.highlight,
            tree_selection_fill_inactive: sys.highlight,
            tree_selection_hover_fill_inactive: sys.highlight,
            // アクセントはハイコントラストでは参照しない。既定値を置いて型を満たす。
            accent: AccentColors::DEFAULT,
            // ハイコントラストでは塗らず、一致範囲の下に現在の文字色で下線を引く（#905 と同じ
            // 「色でなく形」の区別）。この値は使われないが、システム色から採って型を満たす。
            search_match_fill: sys.highlight,
            // 一致位置マーカー（#2294）はハイコントラストでも塗る。描画側が帯の地を背景色で
            // 塗ってから描くので、その上で必ず見える文字色にする（強調色にすると、帯の下の行が
            // 選択面のときに溶けて形も消える）。
            search_marker_fill: sys.window_text,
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
    fn system_fill_family_distinguishes_four_states_on_its_surface() {
        // 状態を色で示す 4 色（#1108 のトースト種別アクセント）は、互いに区別が付き、かつ
        // 自分が載る面から浮いていなければ用を成さない。
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let fills = [
                ("critical", t.system_fill_critical),
                ("success", t.system_fill_success),
                ("caution", t.system_fill_caution),
                ("attention", t.system_fill_attention),
            ];
            for (i, (name_a, a)) in fills.iter().enumerate() {
                assert_ne!(*a, t.solid_background_base, "{name_a} が地に沈んでいる");
                assert_ne!(*a, t.layer_fill_default, "{name_a} がレイヤーに沈んでいる");
                for (name_b, b) in &fills[i + 1..] {
                    assert_ne!(a, b, "{name_a} と {name_b} が同色で状態を分けられない");
                }
            }
        }
    }

    #[test]
    fn system_fill_family_lightens_for_the_dark_surface() {
        // ライト向けの濃い色を暗い地へそのまま置くと沈む。ダーク対が明るい側にあることを固定する。
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        for (name, l, d) in [
            (
                "critical",
                light.system_fill_critical,
                dark.system_fill_critical,
            ),
            (
                "success",
                light.system_fill_success,
                dark.system_fill_success,
            ),
            (
                "caution",
                light.system_fill_caution,
                dark.system_fill_caution,
            ),
            (
                "attention",
                light.system_fill_attention,
                dark.system_fill_attention,
            ),
        ] {
            assert!(
                brightness(d) > brightness(l),
                "{name} のダーク対がライトより明るくない"
            );
        }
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

    /// 無彩色のアクセントでも、ライトの選択・hover が地から離れる。
    ///
    /// `accent_wash` の正規化（V=100%）は無彩色を #FFFFFF にしてしまうので、下限が無いと
    /// **選択も hover も白のまま**になり、両者が同色になって選択を面で示せなくなる
    /// （実機実測: アクセント #767676 で地 #F9F9F9・選択 #FFFFFF・hover #FFFFFF。
    /// 見えていたのはフォーカス枠だけで、複数選択の非フォーカス行には手掛かりが残らない）。
    /// 黒は設定できないが、正規化の分母が無い側も同じ淡色へ着くことを一緒に固定する。
    #[test]
    fn an_achromatic_accent_still_paints_a_visible_hover_and_selection() {
        for (name, accent) in [
            ("灰", 0x808080),
            ("白", 0xFFFFFF),
            ("Win11 グレー", 0x767676),
            ("黒", 0x000000),
        ] {
            let t = ColorTokens::new(
                false,
                AccentColors {
                    accent,
                    ..AccentColors::DEFAULT
                },
            );
            assert_eq!(t.list_hover_fill, to_colorref(0xEFEFEF), "{name}: hover");
            assert_eq!(t.selection_fill, to_colorref(0xE0E0E0), "{name}: 選択");
            // 地・非アクティブ塗り・互いのいずれとも潰れない。地からの距離は彩度の高い
            // アクセント（既定 #0078D4 で 31 / 赤 #D13438 で 33）と同程度に採ってある。
            assert!(
                channel_distance(t.list_hover_fill, t.layer_fill_default) >= 30,
                "{name}: hover が地に沈んでいる"
            );
            assert_ne!(
                t.selection_fill, t.list_hover_fill,
                "{name}: 選択と hover が同色"
            );
            assert_ne!(
                t.selection_fill, t.selection_fill_inactive,
                "{name}: アクティブと非アクティブの選択が同色"
            );
            // 「選択 + hover」だけは非アクティブ塗りの隣に着く（距離 3）。上限では解けない
            // 割り切りなので、値ごと固定して動かしたときに気付けるようにする（理由は
            // [`WASH_DARKEST_CHANNEL_CAP`] の doc）。
            assert_eq!(
                t.selection_hover_fill,
                to_colorref(0xD8D8D8),
                "{name}: 選択 + hover"
            );
            assert_eq!(
                channel_distance(t.selection_hover_fill, t.selection_fill_inactive),
                3,
                "{name}: 選択 + hover と非アクティブ塗りの距離"
            );
        }
    }

    /// 下限は「白へ潰れるぶん」にだけ効く——HSV 彩度（`S = 1 - min / max`）が 60% 以上の
    /// アクセントは 1 bit も動かさない。**色味があるかどうかではなく彩度で決まる**ので、
    /// 境界を割れば色を持つアクセントも動く（S = 50% の #8080FF）。
    #[test]
    fn the_tint_floor_spares_saturated_accents_and_keeps_a_faint_hue() {
        // Explorer 実測（#731）を固定しているアクセントは下限の前後で不変。
        // 正規化後の最暗チャンネルは既定 #0078D4 が 0、赤 #D13438 が 63、#C30052 が 0。
        assert_eq!(accent_wash(0x0078D4, LIST_HOVER_WASH_ALPHA), 0xE5F4FF);
        assert_eq!(accent_wash(0x0078D4, LIST_SELECTION_WASH_ALPHA), 0xCCE9FF);
        assert_eq!(accent_wash(0xD13438, LIST_HOVER_WASH_ALPHA), 0xFFEBEC);
        assert_eq!(accent_wash(0xC30052, LIST_HOVER_WASH_ALPHA), 0xFFE5F0);

        // 境界は HSV 彩度 60%（正規化後の最暗チャンネル = 上限 0x66）。ちょうど 60% の
        // #6666FF は引かれず、50% の #8080FF は引かれる——**色味を持っていても動く側がある**。
        assert_eq!(
            accent_wash(0x6666FF, LIST_HOVER_WASH_ALPHA),
            0xEFEFFF,
            "S=60%（境界）"
        );
        assert_eq!(
            accent_wash(0x8080FF, LIST_HOVER_WASH_ALPHA),
            0xEFEFFC,
            "S=50%"
        );

        // 彩度が低いだけのアクセントは、白へ潰れきる手前で下限に掛かる。引くのは全
        // チャンネル一律なので、チャンネル間の差＝色味の順序はそのまま残る。
        let hover = accent_wash(0x69797E, LIST_HOVER_WASH_ALPHA);
        assert_eq!(hover, 0xEFF3F4);
        let (r, g, b) = ((hover >> 16) & 0xFF, (hover >> 8) & 0xFF, hover & 0xFF);
        assert!(r < g && g < b, "色味の順序が失われている: {hover:#08X}");
    }

    /// 0x00BBGGRR の COLORREF から輝度の目安（R+G+B）を出す。順序比較にのみ使う。
    fn brightness(c: COLORREF) -> u32 {
        (c.0 & 0xFF) + ((c.0 >> 8) & 0xFF) + ((c.0 >> 16) & 0xFF)
    }

    /// 2 色のチャンネル差の総和（|ΔR|+|ΔG|+|ΔB|）。「地から離れているか」の目安に使う。
    fn channel_distance(a: COLORREF, b: COLORREF) -> u32 {
        (0..3)
            .map(|i| ((a.0 >> (i * 8)) & 0xFF).abs_diff((b.0 >> (i * 8)) & 0xFF))
            .sum()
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

    // ------------------------------------------------------------
    // ハイコントラスト（#905）
    // ------------------------------------------------------------

    /// ハイコントラスト黒に近い合成システム配色。`GetSysColor` に依存せず導出規則だけを見る。
    fn hc_black() -> SystemColors {
        SystemColors {
            window: to_colorref(0x000000),
            window_text: to_colorref(0xFFFFFF),
            highlight: to_colorref(0x1AEBFF),
            highlight_text: to_colorref(0x000000),
            gray_text: to_colorref(0x3FF23F),
            hotlight: to_colorref(0xFFFF00),
        }
    }

    #[test]
    fn high_contrast_uses_only_the_given_system_colors() {
        // 合成（半透明の重ね）を 1 か所でも通すと、システム配色に無い中間色が生まれて
        // コントラスト保証が崩れる。全トークンが入力のいずれかと一致することを固定する。
        let sys = hc_black();
        let t = ColorTokens::high_contrast(sys);
        let allowed = [
            sys.window,
            sys.window_text,
            sys.highlight,
            sys.highlight_text,
            sys.gray_text,
            sys.hotlight,
        ];
        let tokens: [(&str, COLORREF); 29] = [
            ("solid_background_base", t.solid_background_base),
            ("layer_fill_default", t.layer_fill_default),
            ("text_primary", t.text_primary),
            ("text_secondary", t.text_secondary),
            ("text_disabled", t.text_disabled),
            ("subtle_fill_secondary", t.subtle_fill_secondary),
            ("subtle_fill_tertiary", t.subtle_fill_tertiary),
            ("control_stroke_default", t.control_stroke_default),
            ("control_stroke_on_layer", t.control_stroke_on_layer),
            ("divider_stroke_default", t.divider_stroke_default),
            ("system_fill_critical", t.system_fill_critical),
            ("system_fill_success", t.system_fill_success),
            ("system_fill_caution", t.system_fill_caution),
            ("system_fill_attention", t.system_fill_attention),
            ("accent_fill_default", t.accent_fill_default),
            ("selection_fill", t.selection_fill),
            ("selection_text", t.selection_text),
            ("selection_hover_fill", t.selection_hover_fill),
            ("selection_fill_inactive", t.selection_fill_inactive),
            (
                "selection_hover_fill_inactive",
                t.selection_hover_fill_inactive,
            ),
            ("selection_stroke", t.selection_stroke),
            ("list_hover_fill", t.list_hover_fill),
            ("list_alternating_fill", t.list_alternating_fill),
            ("focus_stroke", t.focus_stroke),
            ("hover_stroke", t.hover_stroke),
            ("tree_selection_fill", t.tree_selection_fill),
            ("input_field_fill", t.input_field_fill),
            ("input_field_hover_fill", t.input_field_hover_fill),
            ("input_field_pressed_fill", t.input_field_pressed_fill),
        ];
        for (name, value) in tokens {
            assert!(
                allowed.contains(&value),
                "{name} がシステム色に無い値 {:#08x} になっている（合成を通した疑い）",
                value.0
            );
        }
    }

    #[test]
    fn high_contrast_keeps_every_foreground_readable_on_its_own_surface() {
        // 受け入れ条件の核心。面と、その面の上に載る文字が同色になっていないこと。
        let t = ColorTokens::high_contrast(hc_black());
        assert_ne!(t.text_primary, t.layer_fill_default);
        assert_ne!(t.text_secondary, t.layer_fill_default);
        assert_ne!(t.text_primary, t.solid_background_base);
        // 選択面の上は選択用の文字色で描く（地の文字色を流用すると読めない）。
        assert_ne!(t.selection_text, t.selection_fill);
        assert_ne!(t.selection_text, t.text_primary);
        // 線は自分が乗る面から見分けが付くこと。
        assert_ne!(t.divider_stroke_default, t.layer_fill_default);
        assert_ne!(t.focus_stroke, t.layer_fill_default);
        assert_ne!(t.hover_stroke, t.layer_fill_default);
        assert_ne!(t.selection_stroke, t.selection_fill);
    }

    /// #1430: 交互行色の帯の実値。**`config.toml.example` が上書きの例として挙げる色でもある**
    /// ので、導出を変えたらそちらのコメントも直す（`[file_colors]` の既定色と同じ縛り方）。
    ///
    /// アクセントに依らない（帯は無彩色の薄膜で、アクセントの淡色を使う選択・hover とは別系統）。
    #[test]
    fn the_alternating_fill_stays_at_its_documented_values() {
        assert_eq!(
            ColorTokens::new(false, AccentColors::DEFAULT).list_alternating_fill,
            to_colorref(0xF0F0F0),
            "ライト: 地 #F9F9F9 からわずかに暗い側へ"
        );
        assert_eq!(
            ColorTokens::new(true, AccentColors::DEFAULT).list_alternating_fill,
            to_colorref(0x353535),
            "ダーク: 地 #282828 からわずかに明るい側へ"
        );
        // アクセントを変えても帯は動かない。
        let other = AccentColors {
            accent: 0xD13438,
            ..AccentColors::DEFAULT
        };
        for is_dark in [false, true] {
            assert_eq!(
                ColorTokens::new(is_dark, other).list_alternating_fill,
                ColorTokens::new(is_dark, AccentColors::DEFAULT).list_alternating_fill,
                "is_dark={is_dark}: 帯がアクセントに追随している"
            );
        }
    }

    /// #1430: 帯は hover より弱い。
    ///
    /// 帯は「行の位置を追う地」なので、状態表示である hover より強いと状態が読めなくなる。
    /// 実測の地からの距離（|ΔR|+|ΔG|+|ΔB|）:
    ///
    /// | アクセント | ライト hover | ライト帯 | ダーク hover | ダーク帯 |
    /// | --- | ---: | ---: | ---: | ---: |
    /// | 既定 `#0078D4` | 31 | 27 | 111 | 39 |
    /// | 赤 `#D13438` | 33 | 27 | 111 | 39 |
    /// | 灰 `#808080` | 30 | 27 | 111 | 39 |
    ///
    /// 灰の側は #1430 の時点では **18** で、帯 27 と逆転していた（`accent_wash` の正規化
    /// （V=100%）が無彩色を白へ潰していた #1430 以前からの穴。#1937 で正規化に色味の下限
    /// [`WASH_DARKEST_CHANNEL_CAP`] を入れて解消）。**ただし差は 3 しかない**——無彩色では
    /// 帯 `#F0F0F0` と hover `#EFEFEF` が 1 チャンネルあたり 1/255 差で、大小は正しくても
    /// 実質は同値になる。帯の上の hover まで読ませたいなら、帯を一段弱めるか下限を下げる
    /// 必要がある（下げると今度は選択が非アクティブ塗り `#D9D9D9` へ近づく）。有彩色の
    /// アクセントなら色相で分かれるので、この窮屈さは無彩色に限った話。
    #[test]
    fn the_stripe_stays_weaker_than_the_hover_fill() {
        let measure = |accent_rgb: u32, is_dark: bool| {
            let accent = AccentColors {
                accent: accent_rgb,
                ..AccentColors::DEFAULT
            };
            let t = ColorTokens::new(is_dark, accent);
            (
                channel_distance(t.list_hover_fill, t.layer_fill_default),
                channel_distance(t.list_alternating_fill, t.layer_fill_default),
            )
        };

        for (name, accent) in [
            ("既定", 0x0078D4),
            ("赤", 0xD13438),
            ("灰", 0x808080),
            ("白", 0xFFFFFF),
        ] {
            for is_dark in [false, true] {
                let (hover, stripe) = measure(accent, is_dark);
                assert!(
                    stripe < hover,
                    "{name} / is_dark={is_dark}: 帯 {stripe} が hover {hover} より強い"
                );
            }
        }

        // 無彩色アクセントのライトは差が 3 しかない。値ごと固定して、下限（#1937）や帯の
        // 導出を動かしたときに詰まり具合が見えるようにしておく。
        assert_eq!(measure(0x808080, false), (30, 27), "灰アクセント / ライト");
        assert_eq!(measure(0xFFFFFF, false), (30, 27), "白アクセント / ライト");
        // ダークの hover はアクセントに依存しない固定値なので、どのアクセントでも逆転しない。
        assert_eq!(measure(0x808080, true), (111, 39), "灰アクセント / ダーク");
    }

    /// 設定から色を受ける口（#865 の `[file_colors]` と #1430 の交互行色が共有）の綴りの
    /// 受け付け方。**読めない値は `None` を返して呼び出し側がそのキーだけを捨てる**のが前提で、
    /// ここが甘くなると誤った色が既定を置き換える。
    #[test]
    fn hex_parsing_accepts_both_spellings_and_rejects_garbage() {
        assert_eq!(parse_hex_rgb("#A1B2C3"), Some(0xA1B2C3));
        assert_eq!(parse_hex_rgb("a1b2c3"), Some(0xA1B2C3));
        assert_eq!(parse_hex_rgb("  #A1B2C3 "), Some(0xA1B2C3));
        assert_eq!(parse_hex_rgb("#ABC"), None);
        assert_eq!(parse_hex_rgb("#A1B2C3D4"), None);
        assert_eq!(parse_hex_rgb("#GGHHII"), None);
        assert_eq!(parse_hex_rgb(""), None);
        // COLORREF は 0x00BBGGRR。R と B を取り違えると赤と青が入れ替わる。
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        assert_eq!(to_colorref(0x0000FF), COLORREF(0x00FF_0000));
    }

    #[test]
    fn high_contrast_flattens_the_hover_backplate_into_the_ground() {
        // hover は枠で示すため、面は地へ潰しておく（塗ってしまう描画箇所が残っていても
        // 「装飾が出ない」側へ倒れる）。
        let t = ColorTokens::high_contrast(hc_black());
        assert_eq!(t.list_hover_fill, t.layer_fill_default);
        // 交互行色（#1430）も同じ扱い。`Theme::alternating_row_fill` が `None` を返すので
        // そもそも描かないが、万一塗る経路が残っても地と同色で「何も出ない」側へ倒れる。
        assert_eq!(t.list_alternating_fill, t.layer_fill_default);
        assert_eq!(t.subtle_fill_secondary, t.solid_background_base);
        assert_eq!(t.subtle_fill_tertiary, t.solid_background_base);
    }

    #[test]
    fn high_contrast_collapses_the_system_fill_family() {
        // 4 色の塗り分けはハイコントラストでは成立しない（中間色が無い）。色で分けようとしても
        // 分かれないことを固定し、使う側に形（グリフ）での区別を強いる（#1108）。
        let sys = hc_black();
        let t = ColorTokens::high_contrast(sys);
        assert_eq!(t.system_fill_critical, sys.hotlight);
        assert_eq!(t.system_fill_success, sys.hotlight);
        assert_eq!(t.system_fill_caution, sys.hotlight);
        assert_eq!(t.system_fill_attention, sys.hotlight);
    }

    #[test]
    fn high_contrast_flag_separates_the_two_palettes() {
        assert!(ColorTokens::high_contrast(hc_black()).high_contrast);
        for is_dark in [false, true] {
            assert!(!ColorTokens::new(is_dark, AccentColors::DEFAULT).high_contrast);
        }
    }

    #[test]
    fn non_high_contrast_selection_does_not_recolor_text() {
        // `selection_text` の追加でライト/ダークの見た目が変わっていないことを固定する。
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_eq!(t.selection_text, t.text_primary);
        }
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
