//! アイテム状態オーバーレイ（#479）の色解決と行への反映。
//!
//! [`OverlayProvider`](crate::application::overlay_provider::OverlayProvider) が集めた
//! ディレクトリ単位の状態を保持し、[`OverlayDecorator`] が
//! [`ItemRoles::overlays`](crate::application::item_model::ItemRoles::overlays) へ載せる。
//! 描画そのものは renderer の `draw_overlays` が List / Grid 共通で行う（#887）。
//!
//! # 置き場所がディレクトリ単位である理由
//!
//! 走査は「1 ディレクトリぶんを 1 回」で、装飾器が受け取るのは `&FileItem` だけ。そこで表は
//! **走査したディレクトリ → そのディレクトリの結果**という 2 段にし、装飾器は自分が組まれた
//! ディレクトリのぶんだけを引く。1 段の平坦なパス表にすると、タブを開くたびに古いフォルダーの
//! 結果が残り続けて際限なく育つ（[`OverlayBadgeState::retain_dirs`] が現在どこかのタブが
//! 表示しているディレクトリだけを残せるのも、この 2 段構造による）。
//!
//! # ハイコントラスト
//!
//! ハイコントラスト時は色表を空にし、バッジを一切描かない（#905 / #865 と同じ判断。
//! コントラストを保証したい配色に、システムの想定外の色を混ぜない）。
//!
//! # 性能
//!
//! [`RowDecorator::decorate`] は**可視行ごと・再描画ごと**に走る。ここでやるのは
//! 読み取りロック 1 回とハッシュ引き 2 回だけで、走査結果を持たないディレクトリ（＝ Git 管理下
//! でない大多数のフォルダー）は 1 回目の引きで外れて即戻る。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use windows::Win32::Foundation::COLORREF;

use crate::application::item_model::{ItemRoles, OverlayKind, RowDecorator, RowOverlay};
use crate::application::overlay_provider::OverlayStates;
use crate::domain::config::AppConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::overlay_state::OverlayState;
use crate::presentation::theme::color_tokens::ColorTokens;

/// 状態ごとの既定色（`0xRRGGBB`）。ライト/ダークの 2 面を 1 行で並べ、片方だけ足す事故を防ぐ
/// （#865 の `DEFAULT_COLORS` と同じ形）。
///
/// 値は下地（`layer_fill_default`）に対し WCAG 2.1 の**非テキストコントラスト**（1.4.11）が
/// 求める 3:1 以上を満たす（`default_colors_are_visible_on_both_themes` が検証）。色相は
/// 状態ごとに変えてあり、並んだときに見分けが付く。
const DEFAULT_COLORS: &[(OverlayState, u32, u32)] = &[
    // (状態, ライト, ダーク)
    (OverlayState::Modified, 0x8A4B00, 0xF0B06A),
    (OverlayState::Added, 0x136F2E, 0x6FD98A),
    (OverlayState::Removed, 0xB3261E, 0xFF8A80),
    (OverlayState::Conflict, 0x7A3E9D, 0xD9A6F2),
    (OverlayState::Untracked, 0x1A5FB4, 0x8AB8F0),
];

/// 解決済みの色表とディレクトリごとの走査結果。
#[derive(Debug, Default)]
struct OverlayBadgeTable {
    /// 状態 → バッジ色。**空＝バッジを描かない**（ハイコントラスト・設定で無効）。
    colors: HashMap<OverlayState, COLORREF>,
    /// 走査したディレクトリ（[`dir_key`] の文字列）→ その結果。
    by_dir: HashMap<String, OverlayStates>,
}

/// ディレクトリを表のキーにする文字列。`VirtualPath` は `Hash` を持たないため、文字列表現で引く。
pub fn dir_key(dir: &crate::domain::virtual_path::VirtualPath) -> String {
    dir.to_string_lossy()
}

/// 走査結果と色表の共有ハンドル。`WindowState` が 1 つ持ち、各モデルへ差した
/// [`OverlayDecorator`] とテーマ再適用・走査結果の受信が同じ実体を見る。
#[derive(Clone, Default)]
pub struct OverlayBadgeState {
    table: Arc<RwLock<OverlayBadgeTable>>,
}

impl OverlayBadgeState {
    pub fn new() -> Self {
        Self::default()
    }

    /// 現在のテーマ・設定から色表を作り直す（テーマ再適用・設定変更から呼ぶ）。
    ///
    /// 走査結果（[`OverlayBadgeTable::by_dir`]）は触らない。色が変わっても状態は変わらないので、
    /// 走査し直す必要はない（次の再描画で新しい色になる）。
    pub fn refresh_colors(&self, tokens: &ColorTokens, config: &AppConfig) {
        let colors = build_colors(tokens, config);
        if let Ok(mut guard) = self.table.write() {
            guard.colors = colors;
        }
    }

    /// 1 ディレクトリぶんの走査結果を差し替える。空の結果でも**必ず入れる**
    /// （「走査したがバッジは無い」と「まだ走査していない」を区別しないと、
    /// Git 管理下でないフォルダーへ移るたびに前のフォルダーの結果が残る）。
    pub fn set_states(&self, dir_key: String, states: OverlayStates) {
        if let Ok(mut guard) = self.table.write() {
            guard.by_dir.insert(dir_key, states);
        }
    }

    /// `keep` に無いディレクトリの結果を捨てる。タブが表示しているディレクトリだけを残す用途。
    pub fn retain_dirs(&self, keep: &std::collections::HashSet<String>) {
        if let Ok(mut guard) = self.table.write() {
            guard.by_dir.retain(|k, _| keep.contains(k));
        }
    }

    /// バッジを出す状態か（＝色表が空でない）。設定オフとハイコントラストのどちらでも偽になる。
    ///
    /// **走査を起こすかどうかもこれで決める**（`OverlayController::refresh_for_pane`）。描かない
    /// のに走査だけ走らせると、外部プロセスやネットワーク I/O が出しもしない値のために動く。
    /// 判定を色表 1 つに寄せているので、「描くのに走査しない」「走査するのに描かない」の
    /// 食い違いが起こらない。
    pub fn is_active(&self) -> bool {
        self.table
            .read()
            .map(|g| !g.colors.is_empty())
            .unwrap_or(false)
    }

    /// モデル構築（`build_list_model`）時に差す装飾器を返す。`dir_key` はそのモデルが表示する
    /// ディレクトリ。
    pub fn decorator(&self, dir_key: String) -> OverlayDecorator {
        OverlayDecorator {
            table: self.table.clone(),
            dir_key,
        }
    }
}

/// 走査済みの状態をアイコン枠の隅バッジとして載せる [`RowDecorator`]（#479）。
#[derive(Clone)]
pub struct OverlayDecorator {
    table: Arc<RwLock<OverlayBadgeTable>>,
    /// この装飾器が付いたモデルが表示しているディレクトリ。
    dir_key: String,
}

impl RowDecorator for OverlayDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        // `..` は隣のフォルダーの入口であって、このフォルダーの項目ではない（#865 と同じ判断）。
        // 走査側でも除いているが、装飾側でも落としておく（どちらか一方の変更で漏れないように）。
        if item.file_type == FileType::ParentDir {
            return;
        }
        let Ok(table) = self.table.read() else {
            return;
        };
        if table.colors.is_empty() {
            return; // ハイコントラスト・設定で無効。
        }
        let Some(states) = table.by_dir.get(self.dir_key.as_str()) else {
            return; // まだ走査していない／対象外のディレクトリ。
        };
        for badge in states.badges(&item.path) {
            if let Some(color) = table.colors.get(&badge.state) {
                roles.overlays.push(RowOverlay {
                    kind: OverlayKind::Dot { color: color.0 },
                    corner: badge.corner,
                    label_key: Some(badge.state.label_key()),
                });
            }
        }
    }
}

/// 現在のテーマトークンと設定から「状態 → 色」表を組む。
///
/// ハイコントラストでは常に空（引数の設定値によらない）。設定で無効なときも空。
fn build_colors(tokens: &ColorTokens, config: &AppConfig) -> HashMap<OverlayState, COLORREF> {
    if tokens.high_contrast || !config.overlays_enabled() {
        return HashMap::new();
    }
    let dark = is_dark_surface(tokens.layer_fill_default);
    DEFAULT_COLORS
        .iter()
        .map(|(state, light, dk)| (*state, to_colorref(if dark { *dk } else { *light })))
        .collect()
}

/// `0xRRGGBB` を `COLORREF`（`0x00BBGGRR`）へ。
fn to_colorref(rgb: u32) -> COLORREF {
    let (r, g, b) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
    COLORREF((b << 16) | (g << 8) | r)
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

/// 下地が暗いか（#865 の同名関数と同じ判断。テーマの `mode` ではなく実際の下地の明るさで決める）。
fn is_dark_surface(bg: COLORREF) -> bool {
    relative_luminance(colorref_to_rgb(bg)) < 0.5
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
    use crate::application::item_model::OverlayCorner;
    use crate::application::overlay_provider::{
        OverlayProvider, OverlayProviderRegistry, OverlaySession,
    };
    use crate::domain::config::OverlayConfig;
    use crate::domain::error::AppError;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::theme::color_tokens::{AccentColors, SystemColors};
    use std::collections::HashSet;
    use std::path::PathBuf;

    /// バッジに要求するコントラスト比（WCAG 2.1 の非テキスト基準 1.4.11）。
    const MIN_CONTRAST_RATIO: f64 = 3.0;

    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn tokens(dark: bool) -> ColorTokens {
        ColorTokens::new(dark, AccentColors::DEFAULT)
    }

    fn hc_tokens() -> ColorTokens {
        ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        })
    }

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\repo\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn dir() -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from("C:\\repo"))
    }

    /// 指定した名前へ指定した状態を返すだけのプロバイダー。
    struct Fixed(Vec<(&'static str, OverlayState)>, OverlayCorner);
    struct FixedSession(Vec<(&'static str, OverlayState)>);

    impl OverlaySession for FixedSession {
        fn state(&self, item: &FileItem) -> Option<OverlayState> {
            self.0
                .iter()
                .find(|(n, _)| *n == item.name)
                .map(|(_, s)| *s)
        }
    }

    impl OverlayProvider for Fixed {
        fn id(&self) -> &'static str {
            "fixed"
        }
        fn corner(&self) -> OverlayCorner {
            self.1
        }
        fn begin(&self, _dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError> {
            Ok(Some(Box::new(FixedSession(self.0.clone()))))
        }
    }

    /// 走査結果を 1 件作る（実際の経路と同じく registry を通す）。
    fn scan(states: &[(&'static str, OverlayState)], items: &[FileItem]) -> OverlayStates {
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(Fixed(states.to_vec(), OverlayCorner::BottomRight)));
        registry.scan(&dir(), items)
    }

    fn enabled_config() -> AppConfig {
        AppConfig::default()
    }

    fn decorate(state: &OverlayBadgeState, item: &FileItem) -> ItemRoles {
        let mut roles = ItemRoles::default();
        state.decorator(dir_key(&dir())).decorate(item, &mut roles);
        roles
    }

    #[test]
    fn default_colors_are_visible_on_both_themes() {
        // 受け入れ基準「ライト/ダーク両テーマで見分けが付く」を目視でなく検査で押さえる。
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            for (state, light, dk) in DEFAULT_COLORS {
                let fg = if dark { *dk } else { *light };
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "{state:?} の {} 用色 #{fg:06X} は下地 #{bg:06X} に対し {ratio:.2}:1 で {MIN_CONTRAST_RATIO}:1 未満",
                    if dark { "ダーク" } else { "ライト" },
                );
            }
        }
    }

    #[test]
    fn every_state_has_a_color_and_they_are_distinct() {
        // 状態を足して色を忘れると、その状態だけ**静かにバッジが出なくなる**
        // （`decorate` は色が引けない状態を読み飛ばす）。
        for state in OverlayState::ALL {
            assert!(
                DEFAULT_COLORS.iter().any(|(s, _, _)| s == state),
                "{state:?} の色が無い"
            );
        }
        assert_eq!(DEFAULT_COLORS.len(), OverlayState::ALL.len());
        for dark in [false, true] {
            let used: HashSet<u32> = DEFAULT_COLORS
                .iter()
                .map(|(_, l, d)| if dark { *d } else { *l })
                .collect();
            assert_eq!(
                used.len(),
                DEFAULT_COLORS.len(),
                "同じ色を 2 状態が使っている"
            );
        }
    }

    #[test]
    fn scanned_states_reach_the_row_as_overlays() {
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let items = vec![item("a.txt"), item("b.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        let a = decorate(&state, &items[0]);
        assert_eq!(a.overlays.len(), 1);
        assert_eq!(a.overlays[0].corner, OverlayCorner::BottomRight);
        assert_eq!(
            a.overlays[0].kind,
            OverlayKind::Dot {
                color: to_colorref(DEFAULT_COLORS[0].1).0
            }
        );
        // 色だけで意味を伝えないこと。インフォチップ（#896）がここを読んで文字にする。
        assert_eq!(
            a.overlays[0].label_key,
            Some(OverlayState::Modified.label_key())
        );
        // 状態の無い項目は無装飾のまま。
        assert!(decorate(&state, &items[1]).overlays.is_empty());
    }

    #[test]
    fn a_model_only_sees_its_own_directory() {
        // 別フォルダーの走査結果が今のフォルダーの行へ漏れないこと。パスをキーにした 1 段の
        // 表だと、同名ファイルが別フォルダーにあるだけで取り違える。
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let items = vec![item("a.txt")];
        state.set_states(
            "C:\\other".to_string(),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        assert!(decorate(&state, &items[0]).overlays.is_empty());
    }

    #[test]
    fn an_empty_scan_result_replaces_the_previous_one() {
        // 「走査したがバッジ無し」を入れないと、Git 管理下でないフォルダーで前の結果が残る。
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let items = vec![item("a.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );
        assert_eq!(decorate(&state, &items[0]).overlays.len(), 1);

        state.set_states(dir_key(&dir()), OverlayStates::default());
        assert!(decorate(&state, &items[0]).overlays.is_empty());
    }

    #[test]
    fn parent_dir_never_gets_a_badge() {
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let parent = FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\repo\\a.txt"), // 意図的に状態のあるパスを持たせる
            FileType::ParentDir,
            0,
            None,
            0,
        );
        let items = vec![item("a.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        assert!(decorate(&state, &parent).overlays.is_empty());
    }

    #[test]
    fn high_contrast_draws_no_badges() {
        // #905: ハイコントラストでは独自色を混ぜない。状態は保持したまま色だけ落とす。
        let state = OverlayBadgeState::new();
        let items = vec![item("a.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        state.refresh_colors(&hc_tokens(), &enabled_config());
        assert!(decorate(&state, &items[0]).overlays.is_empty());

        // ハイコントラストを抜ければ、走査し直さずに出る。
        state.refresh_colors(&tokens(false), &enabled_config());
        assert_eq!(decorate(&state, &items[0]).overlays.len(), 1);
    }

    #[test]
    fn the_config_switch_turns_the_badges_off() {
        let state = OverlayBadgeState::new();
        let items = vec![item("a.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        let off = AppConfig {
            overlays: Some(OverlayConfig {
                enabled: Some(false),
            }),
            ..AppConfig::default()
        };
        state.refresh_colors(&tokens(false), &off);
        assert!(decorate(&state, &items[0]).overlays.is_empty());
    }

    #[test]
    fn light_and_dark_resolve_to_different_colors() {
        let light = build_colors(&tokens(false), &enabled_config());
        let dark = build_colors(&tokens(true), &enabled_config());
        assert_ne!(
            light.get(&OverlayState::Modified),
            dark.get(&OverlayState::Modified)
        );
    }

    #[test]
    fn retain_keeps_only_the_directories_still_shown() {
        // タブを開くたびに走査結果が積み上がると、長く使うほど表が育つ。逆に残すべき
        // ディレクトリまで落とすと、開いたままのタブのバッジが黙って消える。
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let here = vec![item("a.txt")];
        let gone = vec![FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("C:\\gone\\a.txt"),
            FileType::File,
            0,
            None,
            0,
        )];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &here),
        );
        let mut gone_registry = OverlayProviderRegistry::new();
        gone_registry.register(Arc::new(Fixed(
            vec![("a.txt", OverlayState::Conflict)],
            OverlayCorner::BottomRight,
        )));
        state.set_states(
            "C:\\gone".to_string(),
            gone_registry.scan(
                &VirtualPath::from_physical(PathBuf::from("C:\\gone")),
                &gone,
            ),
        );

        let decorate_in = |dir: &str, item: &FileItem| {
            let mut roles = ItemRoles::default();
            state.decorator(dir.to_string()).decorate(item, &mut roles);
            roles
        };
        assert_eq!(decorate_in("C:\\gone", &gone[0]).overlays.len(), 1);

        let keep: HashSet<String> = [dir_key(&dir())].into_iter().collect();
        state.retain_dirs(&keep);

        assert!(decorate_in("C:\\gone", &gone[0]).overlays.is_empty());
        assert_eq!(decorate(&state, &here[0]).overlays.len(), 1);
    }

    #[test]
    fn colorref_conversion_round_trips() {
        // COLORREF は 0x00BBGGRR。R と B を取り違えると赤と青が入れ替わる。
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        for rgb in [0x000000, 0xFFFFFF, 0x8A4B00] {
            assert_eq!(colorref_to_rgb(to_colorref(rgb)), rgb);
        }
    }
}
