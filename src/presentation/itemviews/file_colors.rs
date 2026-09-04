//! 拡張子別の色分け表示と隠しファイルの淡色表示（#865）、偽装名の警告色（#1372）。
//!
//! 一覧の**名前**の文字色を拡張子グループ（実行 / 書庫 / 画像 / 動画 / 音声 / 文書）ごとに変える
//! （色が及ぶ範囲は renderer 側の責務。サイズ・種類・更新日時の列は既定色のまま）。
//! グループと拡張子の対応は [`FileTypeGroup`] が単一定義として持ち、ここは
//! 「グループ → テーマごとの色」だけを決める。
//!
//! # 仕組み
//!
//! 解決済みの色は [`FileColorTable`]（拡張子 → `COLORREF` の平坦なマップ）に事前展開し、
//! [`FileColorDecorator`] が `Arc<RwLock<_>>` 越しに読む。`RowDecorator::decorate` は
//! **可視行ごと・再描画ごと**に走るため、グループを 1 つずつ舐めて拡張子リストを線形探索する
//! ような実装にはしない（トレイトの doc が禁じている）。
//!
//! 表の再計算はテーマ再適用（`LayoutController::apply_theme_all`）に相乗りする。設定変更
//! （`AppMessage::SettingsChanged`）も同じ関数を通るので、フックはこの 1 か所で足りる。
//! モデルは `Arc` を共有しているだけなので、色が変わってもモデルを組み直す必要はない
//! （次の再描画で新しい色が出る）。
//!
//! # 偽装名の警告（#1372）
//!
//! 偽装を狙って組まれた名前（判定は [`domain::suspicious_name`]）は、拡張子グループの色を
//! **上書きして**警告色で描く。優先度を装飾器の並び順で表さず 1 つの [`RowDecorator`] の中で
//! 解決するのは、両者が同じ `ItemRoles::text_color` を奪い合うため——別々の装飾器にすると
//! 「警告が拡張子色より後」という不変条件が `RowDecorators::into_vec` の並びに埋もれ、
//! 並べ替えた瞬間に警告が静かに消える。
//!
//! 警告は拡張子別色分けの `enabled` から**独立**している（隠しファイルの淡色化と同じ）。
//! 装飾の好みで切った巻き添えに、誤実行を防ぐための表示まで黙ってはいけない。
//!
//! [`domain::suspicious_name`]: crate::domain::suspicious_name
//!
//! # ハイコントラスト
//!
//! ハイコントラスト時は表を空にし、色分けを一切行わない（#905 と同じ理由。コントラストを
//! 保証したい配色に、システムの想定外の色を混ぜない）。隠しファイルの淡色化も、偽装名の
//! 警告色も同様に止める（警告そのものを消すのではなく、**色で伝えるのをやめる**——
//! ハイコントラストは色ではなく形で区別する配色なので、色を足しても伝わらない）。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use windows::Win32::Foundation::COLORREF;

use crate::application::item_model::{ItemRoles, RowDecorator};
use crate::domain::config::AppConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::file_type_group::FileTypeGroup;
use crate::domain::suspicious_name::suspicion;
use crate::presentation::theme::color_tokens::{ColorTokens, parse_hex_rgb, to_colorref};

/// グループごとの既定色（`0xRRGGBB`）。ライト/ダークの 2 面を 1 行で並べ、片方だけ足す事故を防ぐ。
///
/// 値はテーマ既定の下地（`layer_fill_default`）に対し WCAG 2.1 の本文基準 4.5:1 以上の
/// コントラスト比を満たすよう選んである（`default_colors_are_readable_on_both_themes` が検証）。
const DEFAULT_COLORS: &[(FileTypeGroup, u32, u32)] = &[
    // (グループ, ライト, ダーク)
    (FileTypeGroup::Executable, 0xB3261E, 0xFF8A80),
    (FileTypeGroup::Archive, 0x7A3E9D, 0xD9A6F2),
    (FileTypeGroup::Image, 0x136F2E, 0x6FD98A),
    (FileTypeGroup::Video, 0x8A4B00, 0xF0B06A),
    (FileTypeGroup::Audio, 0x00696B, 0x5FD6D9),
    (FileTypeGroup::Document, 0x1A5FB4, 0x8AB8F0),
];

/// 偽装名の警告色（`0xRRGGBB`。ライト, ダーク）。#1372。
///
/// # なぜ橙ではないか
///
/// 元となった As/R は橙を使い、Issue も既定を橙系としていた。しかしこのアプリでは橙が
/// 既に埋まっている——`Video` の既定色が色相 ≈32°、`Executable` が ≈3° で、その間に
/// 警告橙を置くと**最も警告対象になりやすい実行ファイルの色**から 10° ほどしか離れない。
/// 「最優先の警告」が既存グループと見分けられないのでは意味がないため、マゼンタ系を採る。
///
/// 色相環で最も混みやすいのは `Executable`（≈3°）と `Archive`（≈278°）の間で、そこを
/// 二等分する位置が採り得る最大の余裕（約 42°）になる。ライト・ダークとも**その二等分点を
/// 狙って**あり、`warning_color_is_distinct_from_every_group_color` が
/// `MIN_WARNING_HUE_DISTANCE`（40°）を門にして守る。
/// ダーク側を素直に「ライトを明るくした色」にすると `Executable` のダーク色（`#FF8A80`）と
/// R・G が同値になり、**最も弁別が要る組み合わせ**（偽装名 vs 素の実行ファイル）が
/// いちばん近くなるので、青を足して離してある。
const SUSPICIOUS_COLOR: (u32, u32) = (0xA3006E, 0xFF82D1);

/// 解決済みの「拡張子 → 行テキスト色」表。
///
/// 空の表＝色分けなし（設定で無効・ハイコントラスト）。キーが `&'static str` なのは
/// [`FileTypeGroup::extensions`] の静的表をそのまま借りるため（1 行ごとの文字列確保が無い）。
#[derive(Debug, Default)]
pub struct FileColorTable {
    by_extension: HashMap<&'static str, COLORREF>,
    /// 隠し属性の項目を淡色にするか。
    dim_hidden: bool,
    /// 偽装名（#1372）に塗る警告色。`None` は警告なし（設定で無効・ハイコントラスト）。
    /// 判定そのものを走らせるかの門でもあるので、無効時は名前の走査も起きない。
    suspicious: Option<COLORREF>,
}

impl FileColorTable {
    /// 現在のテーマトークンと設定から表を組む。
    ///
    /// ハイコントラストでは常に空・淡色化なしになる（引数の設定値によらない）。
    pub fn build(tokens: &ColorTokens, config: &AppConfig) -> Self {
        if tokens.high_contrast {
            return Self::default();
        }
        // 下地の明暗は 3 種類の色すべてが使うので、`enabled` の早期 return より前に決める。
        let dark = is_dark_surface(tokens.layer_fill_default);
        let mut table = Self {
            by_extension: HashMap::new(),
            dim_hidden: config.dim_hidden_files(),
            // 警告色（#1372）は `enabled` より手前で解決する。拡張子別の色分けを切っても
            // 警告は残る（`dim_hidden` と同じ独立性）。
            suspicious: config
                .warn_suspicious_names()
                .then(|| to_colorref(resolve_suspicious_rgb(config, dark))),
        };
        if !config.file_colors_enabled() {
            return table;
        }
        let overrides = config.file_color_overrides(dark);
        for (group, light_rgb, dark_rgb) in DEFAULT_COLORS {
            // 設定の上書きは項目ごとに解釈する。読めない色・未知のグループ名は
            // そのエントリだけ捨て、他のグループの色は既定のまま生かす。
            let rgb = match overrides.get(group.as_str()) {
                Some(text) => match parse_hex_rgb(text) {
                    Some(rgb) => rgb,
                    None => {
                        log::warn!(
                            "[file_colors] グループ {} の色 {text:?} を解釈できないため既定を使う",
                            group.as_str()
                        );
                        if dark { *dark_rgb } else { *light_rgb }
                    }
                },
                None => {
                    if dark {
                        *dark_rgb
                    } else {
                        *light_rgb
                    }
                }
            };
            let color = to_colorref(rgb);
            for ext in group.extensions() {
                table.by_extension.insert(ext, color);
            }
        }
        for key in overrides.keys() {
            if FileTypeGroup::parse(key).is_none() {
                log::warn!("[file_colors] 未知のグループ名 {key:?} を無視する");
            }
        }
        table
    }

    /// 拡張子（ドットなし）に対応する色。未登録なら `None`。
    ///
    /// 静的表は ASCII 小文字なので、まず入力をそのまま引き、外れたときだけ小文字化して
    /// 引き直す。ほとんどの拡張子は既に小文字で、1 行ごとの確保を避けられる。
    fn color_for_extension(&self, ext: &str) -> Option<COLORREF> {
        if let Some(color) = self.by_extension.get(ext) {
            return Some(*color);
        }
        if ext.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = ext.to_ascii_lowercase();
            return self.by_extension.get(lower.as_str()).copied();
        }
        None
    }
}

/// 設定と下地の明暗から警告色（`0xRRGGBB`）を決める。読めない上書きは既定へ倒す。
///
/// グループ色の上書きと同じく「壊れた 1 行で機能ごと落とさない」——警告色が読めないから
/// といって警告を出さなくなるのは、設定の書き損じが安全機能を黙らせることになる。
fn resolve_suspicious_rgb(config: &AppConfig, dark: bool) -> u32 {
    let (light_rgb, dark_rgb) = SUSPICIOUS_COLOR;
    let fallback = if dark { dark_rgb } else { light_rgb };
    match config.suspicious_name_color(dark) {
        Some(text) => parse_hex_rgb(text).unwrap_or_else(|| {
            log::warn!("[file_colors] 偽装名の警告色 {text:?} を解釈できないため既定を使う");
            fallback
        }),
        None => fallback,
    }
}

/// 色表の共有ハンドル。`WindowState` が 1 つ持ち、各モデルの
/// [`FileColorDecorator`] とテーマ再適用が同じ実体を見る。
#[derive(Clone, Default)]
pub struct FileColorState {
    table: Arc<RwLock<FileColorTable>>,
}

impl FileColorState {
    pub fn new() -> Self {
        Self::default()
    }

    /// 現在のテーマ・設定から色表を作り直す（テーマ再適用・設定変更から呼ぶ）。
    /// 既存のモデルは `Arc` 越しに同じ実体を見ているため、次の再描画で新しい色になる。
    pub fn refresh(&self, tokens: &ColorTokens, config: &AppConfig) {
        let table = FileColorTable::build(tokens, config);
        if let Ok(mut guard) = self.table.write() {
            *guard = table;
        }
    }

    /// モデル構築（`build_list_model`）時に差す装飾器を返す。
    pub fn decorator(&self) -> FileColorDecorator {
        FileColorDecorator {
            table: self.table.clone(),
        }
    }
}

/// 拡張子グループの色と隠しファイルの淡色表示（#865）、偽装名の警告色（#1372）を行う
/// [`RowDecorator`]。
#[derive(Clone)]
pub struct FileColorDecorator {
    table: Arc<RwLock<FileColorTable>>,
}

impl RowDecorator for FileColorDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        // `..` は隣接フォルダーの入口であって、そのフォルダーの項目ではない。属性も名前も
        // 親のものが入り得るので、色分け・淡色化のどちらの対象にもしない（#1274 / #1103 と同型）。
        if item.file_type == FileType::ParentDir {
            return;
        }
        let Ok(table) = self.table.read() else {
            return;
        };
        // 偽装名の警告（#1372）が拡張子グループの色に**優先する**。`invoice.pdf.exe` は
        // 実行ファイルでもあるが、ここで実行ファイル色を出しては「実行ファイルだと分かる形で
        // 表示されている」ことになり、警告の意味が消える。
        //
        // 表が警告色を持たない（設定で無効・ハイコントラスト）ときは短絡して、名前の走査
        // （`suspicion`）自体を起こさない——`decorate` は可視行ごと・再描画ごとに走る。
        if let Some(color) = table.suspicious
            && suspicion(&item.name, item.is_dir()).is_some()
        {
            roles.text_color = Some(color.0);
        }
        // ディレクトリは拡張子を持ち得る（`foo.bak\`）が、グループ分けは中身の種別を表すもの
        // なので付けない。検索の `type=` フィルターが `!item.is_dir()` を課すのと同じ判断。
        //
        // 拡張子は `path` ではなく実名から取る（[`FileItem::extension_str`]）。Google Drive / Box は
        // `path` が `gdrive://{id}` / `box://{id}` の不透明 ID で拡張子を持たず、`path` を見ると
        // これらの FS のファイルが**丸ごと無色**になる。
        else if !item.is_dir()
            && let Some(ext) = item.extension_str()
            && let Some(color) = table.color_for_extension(ext)
        {
            roles.text_color = Some(color.0);
        }
        if table.dim_hidden && item.is_hidden() {
            roles.dimmed = true;
        }
    }
}

// 綴りの解釈（`parse_hex_rgb`）と `COLORREF` への変換（`to_colorref`）は
// `presentation::theme::color_tokens` から借りる。交互行色（#1430）も設定から色を受けるので、
// 受け付ける綴りが 2 か所で少しずつずれないよう解釈器を 1 本にしてある。

/// 下地が暗いか。ダーク/ライトのどちらの既定色を採るかの判定に使う。
///
/// テーマの `mode` ではなく**実際の下地の明るさ**で決めるのは、`ThemeMode::System` の解決結果を
/// ここで再現しないため。トークンは既に解決済みの色なので、それを見れば必ず一致する。
fn is_dark_surface(bg: COLORREF) -> bool {
    relative_luminance(colorref_to_rgb(bg)) < 0.5
}

/// `COLORREF`（`0x00BBGGRR`）を `0xRRGGBB` へ。
fn colorref_to_rgb(color: COLORREF) -> u32 {
    let (b, g, r) = (
        (color.0 >> 16) & 0xFF,
        (color.0 >> 8) & 0xFF,
        color.0 & 0xFF,
    );
    (r << 16) | (g << 8) | b
}

/// WCAG 2.1 の相対輝度（0.0..=1.0）。
fn relative_luminance(rgb: u32) -> f64 {
    let channel = |shift: u32| {
        let c = ((rgb >> shift) & 0xFF) as f64 / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::FileColorConfig;
    use crate::presentation::theme::color_tokens::{AccentColors, SystemColors};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// 既定色に要求するコントラスト比（WCAG 2.1 の本文テキスト基準）。
    const MIN_CONTRAST_RATIO: f64 = 4.5;

    /// WCAG 2.1 のコントラスト比（1.0..=21.0）。
    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn tokens(dark: bool) -> ColorTokens {
        ColorTokens::new(dark, AccentColors::DEFAULT)
    }

    /// ローカル FS の項目（`path` の末尾が `name` と一致する）。
    fn item(name: &str, file_type: FileType, attributes: u32) -> FileItem {
        item_at(name, &format!("C:\\dir\\{name}"), file_type, attributes)
    }

    /// `name` と `path` を独立に与える。フラット ID の FS（`gdrive://` / `box://`）のように、
    /// パスから実名を復元できない項目を組み立てるため。
    fn item_at(name: &str, path: &str, file_type: FileType, attributes: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            file_type,
            0,
            None,
            attributes,
        )
    }

    fn decorate(state: &FileColorState, item: &FileItem) -> ItemRoles {
        let mut roles = ItemRoles::default();
        state.decorator().decorate(item, &mut roles);
        roles
    }

    /// 既定を素直に使う設定（セクションごと無い旧 config と同じ状態）。
    fn default_config() -> AppConfig {
        AppConfig::default()
    }

    #[test]
    fn default_colors_are_readable_on_both_themes() {
        // 受け入れ基準「ライト/ダーク両テーマで可読性が保たれる」を目視でなく検査で押さえる。
        // 色を足す・変えるときはここが門になる。偽装名の警告色（#1372）も同じ門を通す
        // ——最優先で目に入るべき色が、下地に沈んでいては本末転倒。
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let subjects = DEFAULT_COLORS
                .iter()
                .map(|(group, light_rgb, dark_rgb)| {
                    (group.as_str(), if dark { *dark_rgb } else { *light_rgb })
                })
                .chain(std::iter::once(("偽装名の警告", warning)));
            for (label, fg) in subjects {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "{label} の {} 用色 #{fg:06X} は下地 #{bg:06X} に対し {ratio:.2}:1 で {MIN_CONTRAST_RATIO}:1 未満",
                    if dark { "ダーク" } else { "ライト" },
                );
            }
        }
    }

    /// 警告色に要求する、どのグループ色からの色相差（度）。
    ///
    /// 「最優先の警告」は一目で他と違って見えなければ意味がない。Issue が挙げた橙は
    /// `Video`（≈32°）と `Executable`（≈3°）に挟まれてこの距離を取れず、既定を
    /// マゼンタ系にした理由そのものがここに書いてある。
    ///
    /// 値は**採り得る最大（`Executable` と `Archive` の間を二等分した約 42°）のすぐ下**に
    /// 置いてある。緩めると「門は通るが実際には近い」色を見逃す——実際、最初のダーク既定
    /// `#FF8AC8` は `Executable` のダーク色と 36.5° しか離れておらず、門が 25° だったために
    /// 素通りしていた（セルフレビュー medium）。
    const MIN_WARNING_HUE_DISTANCE: f64 = 40.0;

    /// `0xRRGGBB` の色相（0..360 度）。無彩色（R=G=B）は `None`。
    fn hue_degrees(rgb: u32) -> Option<f64> {
        let (r, g, b) = (
            ((rgb >> 16) & 0xFF) as f64 / 255.0,
            ((rgb >> 8) & 0xFF) as f64 / 255.0,
            (rgb & 0xFF) as f64 / 255.0,
        );
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let chroma = max - min;
        if chroma <= f64::EPSILON {
            return None;
        }
        let h = if max == r {
            ((g - b) / chroma).rem_euclid(6.0)
        } else if max == g {
            (b - r) / chroma + 2.0
        } else {
            (r - g) / chroma + 4.0
        };
        Some((h * 60.0).rem_euclid(360.0))
    }

    /// 色相環上の最短距離（0..=180 度）。
    fn hue_distance(a: f64, b: f64) -> f64 {
        let d = (a - b).abs().rem_euclid(360.0);
        d.min(360.0 - d)
    }

    #[test]
    fn warning_color_is_distinct_from_every_group_color() {
        // 警告色を拡張子グループのどれかと同系にすると、「最優先の警告」がただの
        // 別グループに見える。既定色を変えるときはここが門になる（橙を選ぶと
        // `executable` / `video` との距離で落ちる）。
        for dark in [false, true] {
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let warning_hue = hue_degrees(warning)
                .unwrap_or_else(|| panic!("警告色 #{warning:06X} が無彩色で色相を持たない"));
            for (group, light_rgb, dark_rgb) in DEFAULT_COLORS {
                let fg = if dark { *dark_rgb } else { *light_rgb };
                let Some(group_hue) = hue_degrees(fg) else {
                    continue;
                };
                let distance = hue_distance(warning_hue, group_hue);
                assert!(
                    distance >= MIN_WARNING_HUE_DISTANCE,
                    "警告色 #{warning:06X}（色相 {warning_hue:.0}°）は {} の {} 用色 #{fg:06X}（{group_hue:.0}°）と {distance:.0}° しか離れていない",
                    group.as_str(),
                    if dark { "ダーク" } else { "ライト" },
                );
            }
        }
    }

    #[test]
    fn default_colors_cover_every_extension_backed_group() {
        // 拡張子を持つグループに色を割り当て忘れると、そのグループだけ静かに無色になる。
        // グループを足したらここで落ちる。
        for group in FileTypeGroup::ALL {
            let has_extensions = !group.extensions().is_empty();
            let has_color = DEFAULT_COLORS.iter().any(|(g, _, _)| g == group);
            assert_eq!(
                has_extensions,
                has_color,
                "{} の拡張子表と既定色の有無が食い違う",
                group.as_str()
            );
        }
    }

    /// `config.toml.example` の `# [file_colors.<theme>]` ブロックから
    /// 「グループ名 → `0xRRGGBB`」を読む。
    fn documented_colors(theme: &str) -> BTreeMap<String, u32> {
        let example = include_str!("../../../config.toml.example");
        let header = format!("# [file_colors.{theme}]");
        let mut out = BTreeMap::new();
        let mut inside = false;
        for line in example.lines() {
            let line = line.trim_end();
            if line == header {
                inside = true;
                continue;
            }
            if !inside {
                continue;
            }
            // コメント記号だけの行・非コメント行でブロックの終わり。
            let Some(body) = line.strip_prefix("# ") else {
                break;
            };
            let Some((name, value)) = body.split_once('=') else {
                break;
            };
            let rgb = parse_hex_rgb(value.trim().trim_matches('"'))
                .unwrap_or_else(|| panic!("example の {theme} 行が読めない: {line}"));
            out.insert(name.trim().to_string(), rgb);
        }
        assert!(!out.is_empty(), "example に {header} ブロックが無い");
        out
    }

    #[test]
    fn config_example_documents_the_current_defaults() {
        // 既定色やグループを変えたのに `config.toml.example` が古いまま、という drift を止める
        // （キーバインド一覧が `binding.rs` の表と同期しているのと同じ狙い）。
        for (theme, dark) in [("light", false), ("dark", true)] {
            let documented = documented_colors(theme);
            let actual: BTreeMap<String, u32> = DEFAULT_COLORS
                .iter()
                .map(|(g, light, dk)| (g.as_str().to_string(), if dark { *dk } else { *light }))
                .collect();
            assert_eq!(
                documented, actual,
                "config.toml.example の [file_colors.{theme}] が既定色と食い違う"
            );
        }
    }

    #[test]
    fn light_and_dark_resolve_to_different_colors() {
        let light = FileColorTable::build(&tokens(false), &default_config());
        let dark = FileColorTable::build(&tokens(true), &default_config());
        let l = light.color_for_extension("exe").expect("ライトで色がない");
        let d = dark.color_for_extension("exe").expect("ダークで色がない");
        assert_ne!(l, d, "テーマで色が切り替わっていない");
    }

    #[test]
    fn known_extension_gets_group_color() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let expected = to_colorref(DEFAULT_COLORS[0].1).0; // Executable / ライト
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            Some(expected)
        );
        // 大文字の拡張子も同じ色になる。
        assert_eq!(
            decorate(&state, &item("SETUP.EXE", FileType::File, 0)).text_color,
            Some(expected)
        );
    }

    #[test]
    fn flat_id_filesystems_are_colored_by_display_name() {
        // Google Drive / Box の `path` は `gdrive://{id}` / `box://{id}` という不透明 ID で、
        // 拡張子を持たない。`path` から拡張子を取る実装ではこれらの FS のファイルが丸ごと
        // 無色になる（PR#1285 レビュー P2）。判定は実名（`name`）から行う。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let document = to_colorref(DEFAULT_COLORS[5].1).0; // Document / ライト
        for path in ["gdrive://1a2B3c4D5e", "box://1234567890"] {
            assert_eq!(
                decorate(&state, &item_at("report.pdf", path, FileType::File, 0)).text_color,
                Some(document),
                "{path} が実名で色分けされない"
            );
        }
    }

    #[test]
    fn opaque_id_path_is_never_read_as_an_extension() {
        // 逆向きの守り: ID に `.` が紛れ込んでも、それを拡張子と誤読して色を付けない。
        // 実名に拡張子が無ければ無色が正しい。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("README", "gdrive://abc.exe", FileType::File, 0)
            )
            .text_color,
            None
        );
    }

    #[test]
    fn unknown_extension_and_directories_stay_uncolored() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(&state, &item("notes.qqq", FileType::File, 0)).text_color,
            None
        );
        assert_eq!(
            decorate(&state, &item("noext", FileType::File, 0)).text_color,
            None
        );
        // 拡張子付きのディレクトリ（`foo.zip\`）は書庫ではないので色を付けない。
        assert_eq!(
            decorate(&state, &item("foo.zip", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn hidden_items_are_dimmed_but_parent_dir_is_not() {
        const HIDDEN: u32 = 0x2;
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert!(decorate(&state, &item("secret.txt", FileType::File, HIDDEN)).dimmed);
        assert!(!decorate(&state, &item("plain.txt", FileType::File, 0)).dimmed);
        // `..` は親の属性を持ち得るが、装飾の対象にしない。
        let parent = decorate(&state, &item("..", FileType::ParentDir, HIDDEN));
        assert!(!parent.dimmed);
        assert_eq!(parent.text_color, None);
    }

    #[test]
    fn hidden_dimming_survives_disabled_coloring() {
        // `enabled=false` は色分けだけを切る。淡色表示は独立した設定なので残る。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
        assert!(decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
    }

    #[test]
    fn dim_hidden_can_be_turned_off_alone() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                dim_hidden: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert!(!decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
        // 色分けのほうは生きている。
        assert!(
            decorate(&state, &item("setup.exe", FileType::File, 0))
                .text_color
                .is_some()
        );
    }

    #[test]
    fn high_contrast_disables_both_axes() {
        // #905: ハイコントラストでは独自色も淡色化も入れない（設定が有効でも）。
        // ハイコントラスト黒（既定の「ハイコントラスト #1」相当）を与える。
        let hc = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let state = FileColorState::new();
        state.refresh(&hc, &default_config());
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
        assert!(!decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
    }

    #[test]
    fn config_override_replaces_only_that_group() {
        let mut light = BTreeMap::new();
        light.insert("executable".to_string(), "#123456".to_string());
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                light: Some(light),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let table = FileColorTable::build(&tokens(false), &config);
        assert_eq!(
            table.color_for_extension("exe"),
            Some(to_colorref(0x123456))
        );
        // 書いていないグループは既定のまま。
        assert_eq!(
            table.color_for_extension("zip"),
            Some(to_colorref(DEFAULT_COLORS[1].1))
        );
    }

    #[test]
    fn broken_override_entries_do_not_take_down_the_rest() {
        // 壊れた 1 行で表全体が空になったり、既定へ総崩れしたりしないこと。
        let mut light = BTreeMap::new();
        light.insert("executable".to_string(), "not-a-color".to_string());
        light.insert("nonexistent-group".to_string(), "#FFFFFF".to_string());
        light.insert("archive".to_string(), "#654321".to_string());
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                light: Some(light),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let table = FileColorTable::build(&tokens(false), &config);
        // 読めない色のグループは既定へ倒れる。
        assert_eq!(
            table.color_for_extension("exe"),
            Some(to_colorref(DEFAULT_COLORS[0].1))
        );
        // 正しく書けた別グループは反映される。
        assert_eq!(
            table.color_for_extension("zip"),
            Some(to_colorref(0x654321))
        );
    }

    /// `parse_hex_rgb` / `to_colorref` の綴りの受け付け方そのものは、実装のある
    /// `theme::color_tokens` 側で固定してある（#1430 で共有した）。ここは**この モジュール固有の
    /// `colorref_to_rgb` との往復**だけを見る。
    #[test]
    fn colorref_conversion_round_trips() {
        // COLORREF は 0x00BBGGRR。R と B を取り違えると赤と青が入れ替わる。
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        assert_eq!(to_colorref(0x0000FF), COLORREF(0x00FF_0000));
        for rgb in [0x000000, 0xFFFFFF, 0x123456, 0xA1B2C3] {
            assert_eq!(colorref_to_rgb(to_colorref(rgb)), rgb);
        }
    }

    #[test]
    fn dark_surface_detection_matches_theme() {
        assert!(!is_dark_surface(tokens(false).layer_fill_default));
        assert!(is_dark_surface(tokens(true).layer_fill_default));
    }

    #[test]
    fn refresh_swaps_colors_for_live_decorators() {
        // テーマ変更でモデルを組み直さずに済むこと（装飾器は Arc 共有の表を見る）。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let decorator = state.decorator();
        let mut before = ItemRoles::default();
        decorator.decorate(&item("setup.exe", FileType::File, 0), &mut before);

        state.refresh(&tokens(true), &default_config());
        let mut after = ItemRoles::default();
        decorator.decorate(&item("setup.exe", FileType::File, 0), &mut after);

        assert!(before.text_color.is_some() && after.text_color.is_some());
        assert_ne!(before.text_color, after.text_color);
    }

    // --- 偽装名の警告色（#1372） ---------------------------------------------

    /// そのテーマでの警告色（`ItemRoles::text_color` に入る生値）。
    fn warning(dark: bool) -> Option<u32> {
        let (light_rgb, dark_rgb) = SUSPICIOUS_COLOR;
        Some(to_colorref(if dark { dark_rgb } else { light_rgb }).0)
    }

    /// `# [file_colors]` ブロック**の中**から `# <key> = "#RRGGBB"` を読む。
    ///
    /// `documented_colors` と同じくヘッダーからブロックを切り出す。example 全体を総なめに
    /// すると、将来別のセクションに同名のキーが現れたとき `[file_colors]` の行が古いままでも
    /// テストが通ってしまう＝drift 検出が危険側へ空回りする。
    ///
    /// ブロックの終わりは「コメントでない行」か「次の `# [...]` ヘッダー」。説明文の行や
    /// 区切りの `#` 単独行は読み飛ばす（`documented_colors` が `=` の無い行で打ち切るのとは
    /// 違い、こちらのブロックには散文が挟まっている）。値の後ろにコメントが続いても
    /// 拾えるよう、引用符の中だけを見る。
    fn documented_scalar_color(key: &str) -> u32 {
        let example = include_str!("../../../config.toml.example");
        let mut inside = false;
        for line in example.lines() {
            let line = line.trim_end();
            if line == "# [file_colors]" {
                inside = true;
                continue;
            }
            if !inside {
                continue;
            }
            if !line.starts_with('#') || line.starts_with("# [") {
                break;
            }
            let Some(body) = line.strip_prefix("# ") else {
                continue;
            };
            let Some((name, value)) = body.split_once('=') else {
                continue;
            };
            if name.trim() != key {
                continue;
            }
            let quoted = value
                .split('"')
                .nth(1)
                .unwrap_or_else(|| panic!("example の {key} 行に引用符付きの色が無い: {line}"));
            return parse_hex_rgb(quoted)
                .unwrap_or_else(|| panic!("example の {key} 行が読めない: {line}"));
        }
        panic!("example の [file_colors] ブロックに {key} の行が無い");
    }

    #[test]
    fn config_example_documents_the_warning_color() {
        // グループ色と同じく、既定を変えたのに example が古いまま、という drift を止める。
        assert_eq!(
            documented_scalar_color("suspicious_light"),
            SUSPICIOUS_COLOR.0
        );
        assert_eq!(
            documented_scalar_color("suspicious_dark"),
            SUSPICIOUS_COLOR.1
        );
    }

    #[test]
    fn suspicious_names_get_the_warning_color() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        // 3 つの規則それぞれが実際に色まで届くこと（domain の判定が通っていても、
        // 装飾器が `suspicion` を呼んでいなければここで落ちる）。
        for name in [
            "photo\u{202E}gnp.exe",
            "document.txt          .exe",
            "invoice.pdf.exe",
        ] {
            assert_eq!(
                decorate(&state, &item(name, FileType::File, 0)).text_color,
                warning(false),
                "{name} が警告色にならない"
            );
        }
    }

    #[test]
    fn the_warning_outranks_the_extension_color() {
        // `invoice.pdf.exe` は実行ファイルでもある。ここで実行ファイル色が出ると
        // 「実行ファイルだと分かる形で表示されている」ことになり、警告の意味が消える。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let executable = to_colorref(DEFAULT_COLORS[0].1).0;
        let colored = decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color;
        assert_eq!(colored, warning(false));
        assert_ne!(colored, Some(executable));
    }

    #[test]
    fn the_warning_follows_the_theme() {
        let state = FileColorState::new();
        for dark in [false, true] {
            state.refresh(&tokens(dark), &default_config());
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
                warning(dark),
                "dark={dark} で警告色がテーマに追随しない"
            );
        }
    }

    #[test]
    fn suspicious_directories_are_warned_by_name_only() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        // 双方向制御文字はフォルダー名でも表示順を壊すので警告する。
        assert_eq!(
            decorate(&state, &item("資料\u{202E}", FileType::Directory, 0)).text_color,
            warning(false)
        );
        // 拡張子由来の規則はフォルダーには当てない（中身の種別を表さないため）。
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn parent_dir_is_never_warned() {
        // `..` は隣接フォルダーの入口で、名前も属性も親のものが入り得る。早期 return を
        // 警告より後ろへ動かすとここで落ちる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("photo\u{202E}gnp.exe", "C:\\dir", FileType::ParentDir, 0)
            )
            .text_color,
            None
        );
    }

    #[test]
    fn ordinary_names_keep_their_group_color() {
        // 逆向きの守り: 警告を足したことで普通のファイルの色が変わってはいけない。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(&state, &item("report.pdf", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[5].1).0) // Document
        );
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[0].1).0) // Executable
        );
    }

    #[test]
    fn the_warning_survives_disabled_coloring() {
        // 装飾（拡張子別色分け）を切っても、誤実行を防ぐための警告は残る。
        // `dim_hidden` と同じ独立性——`enabled` の早期 return より手前で解決している。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
        // 普通の実行ファイルは無色（色分けは確かに切れている）。
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
    }

    #[test]
    fn the_warning_can_be_turned_off_alone() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                warn_suspicious_names: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        // 警告は消え、拡張子グループの色（実行ファイル）へ戻る。
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[0].1).0)
        );
        // 拡張子を持たない偽装名は完全に無色。
        assert_eq!(
            decorate(&state, &item("資料\u{202E}", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn high_contrast_drops_the_warning_too() {
        // #905 と同じ判断。ハイコントラストは色ではなく形で区別する配色なので、
        // 警告色を混ぜてもコントラストを崩すだけで何も伝わらない。
        let hc = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let state = FileColorState::new();
        state.refresh(&hc, &default_config());
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            None
        );
    }

    #[test]
    fn warning_color_override_applies_per_theme() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                suspicious_light: Some("#123456".to_string()),
                suspicious_dark: Some("#654321".to_string()),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        for (dark, expected) in [(false, 0x123456), (true, 0x654321)] {
            state.refresh(&tokens(dark), &config);
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
                Some(to_colorref(expected).0),
                "dark={dark} で上書きが効かない"
            );
        }
    }

    #[test]
    fn broken_warning_color_falls_back_instead_of_silencing_the_warning() {
        // 設定の書き損じで安全機能が黙るのが最悪。読めない色は既定へ倒し、警告は出し続ける。
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                suspicious_light: Some("not-a-color".to_string()),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
    }

    #[test]
    fn hidden_suspicious_items_are_dimmed_and_still_warned() {
        // 警告と `dimmed` は別のフィールド。早期 return で警告を返すと淡色化が落ちる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &item("invoice.pdf.exe", FileType::File, 0x2));
        assert_eq!(roles.text_color, warning(false));
        assert!(roles.dimmed);
    }

    #[test]
    fn the_warning_defaults_to_on_through_the_decorator() {
        // `[file_colors]` セクションはあるが警告のキーが無い旧 config。アクセサ単体の既定
        // （`test_suspicious_name_warning_defaults_to_on`）とは別に、**装飾器まで通して**
        // 既定 ON を固定する。
        let config = AppConfig {
            file_colors: Some(FileColorConfig::default()),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
    }

    #[test]
    fn non_directory_file_types_go_through_the_extension_rules() {
        // `FileItem::is_dir()` は `Directory` のみ真。書庫・シンボリックリンク・シェル
        // 名前空間の項目は「ファイル」として拡張子規則に掛かる（拡張子別色分けと同じ扱い）。
        // `is_dir()` を `FileType::is_dir()`（`ParentDir` も含む）へ取り違えると変わる。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        for file_type in [
            FileType::Archive,
            FileType::Symlink,
            FileType::ShellNamespace,
            FileType::Unknown,
        ] {
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", file_type, 0)).text_color,
                warning(false),
                "{file_type:?} が拡張子規則の対象になっていない"
            );
        }
    }

    #[test]
    fn flat_id_filesystems_are_warned_by_display_name() {
        // 拡張子別色分けと同じ穴（PR#1285 レビュー P2）を警告側でも塞ぐ。判定材料は
        // `path` ではなく実名——`gdrive://` の不透明 ID には偽装名が現れない。
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("invoice.pdf.exe", "gdrive://1a2B3c4D5e", FileType::File, 0)
            )
            .text_color,
            warning(false)
        );
    }
}
