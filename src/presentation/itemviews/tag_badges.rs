//! ファイルタグ（#641 / #1317）の色解決と行への反映。
//!
//! [`TagManager`](crate::application::tag_manager::TagManager) が持つ付与を
//! [`TagDecorator`] が [`ItemRoles`] へ載せる——アイコン枠の隅バッジ（`overlays`）と
//! 「タグ」列のテキスト（`tags_text`）の 2 つ。描画そのものは renderer の `draw_overlays` が
//! List / Grid 共通で行う（#887）。状態オーバーレイ（#479）の `overlay_badges` と同じ形で、
//! 違うのは表の引き方だけ。
//!
//! 同じ色表からもう 1 つ出るのが、**タグそのものを表す行／ノードのアイコン色**
//! （[`TagState::icon_tint_for_location`], #1771）。付いているタグを項目の隅へ出す上の 2 つと
//! 違い、こちらは `tag://{id}` という**タグ自身**の見た目で、ツリーの「タグ」節の子と
//! `tag://` の一覧が引く。表を共有するので、行の丸と一覧のアイコンで色がずれることはない。
//!
//! # ディレクトリ単位にしない理由
//!
//! #479 の状態オーバーレイは「1 フォルダーを 1 回走査した結果」なので `dir → パス → 状態` の
//! 2 段だった。タグは走査で得るものではなく**アプリが持っている表そのもの**で、タブを渡り
//! 歩いても育たない（付いているぶんしか無い）。したがって平坦な「正規 URL → タグ」1 段でよい。
//!
//! # 隅は右上（#479 とぶつけない）
//!
//! 状態オーバーレイは右下を使う。タグを同じ隅へ置くと、Git 管理下のフォルダーでバッジが
//! 重なって両方読めなくなる。
//!
//! # 性能
//!
//! [`RowDecorator::decorate`] は**可視行ごと・再描画ごと**に走る。タグが 1 つも無いあいだは
//! 読み取りロック 1 回で即戻る（大多数の利用者・大多数のフォルダーがこの経路）。付与がある
//! ときだけ、その行の正規 URL を 1 つ組んでハッシュを 1 回引く。
//!
//! 正規 URL の導出を装飾器の中で行うのは、**付与側と同じ関数**
//! （[`item_identity_key`](crate::application::navigator::item_identity_key)）を通すため。
//! 事前計算した表を渡す形にすると、その表を組む側が導出をもう 1 か所持つことになり、
//! フラット ID のクラウド（#774）のような例外を片方だけ取りこぼす。
//!
//! # ハイコントラストで止めるのは「色」だけ
//!
//! ハイコントラスト時は色表を空にし、**バッジ（色の丸）だけ**を描かない（#905 / #865 / #479 と
//! 同じ判断。コントラストを保証したい配色に、システムの想定外の色を混ぜない）。
//!
//! **タグ名・「タグ」列・インフォチップ・付与/解除メニューは残す。** 止めるべきは独自色の表現で
//! あって機能そのものではない——ここを 1 つのフラグにまとめると、ハイコントラスト利用者だけが
//! 非色覚的な手掛かり（タグ名）まで失い、付与も管理もできなくなる。そのため「機能が使えるか」
//! （[`TagState::is_active`]、設定だけで決まる）と「色を描けるか」（色表が空でないか）を
//! 別の軸として持つ。
//!
//! 設定 `[tags] enabled = false` は利用者自身の明示的なオプトアウトなので、こちらは全部止める。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use windows::Win32::Foundation::COLORREF;

use crate::application::item_model::{
    ItemRoles, OverlayCorner, OverlayKind, RowDecorator, RowOverlay,
};
use crate::application::navigator::{item_identity_key, scope_witness};
use crate::application::tag_manager::TagManager;
use crate::domain::config::AppConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::tag::{TagColor, TagId, TagStore};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::theme::color_tokens::ColorTokens;

/// タグのバッジを置く隅。状態オーバーレイ（#479）の右下と重ならないようにする。
const TAG_CORNER: OverlayCorner = OverlayCorner::TopRight;

/// 色ごとの既定色（`0xRRGGBB`）。ライト/ダークの 2 面を 1 行で並べ、片方だけ足す事故を防ぐ
/// （#865 / #479 の `DEFAULT_COLORS` と同じ形）。
///
/// 値は下地（`layer_fill_default`）に対し WCAG 2.1 の**非テキストコントラスト**（1.4.11）が
/// 求める 3:1 以上を満たす（`default_colors_are_visible_on_both_themes` が検証）。
/// 利用者が任意の hex を選べない（[`TagColor`] が固定パレット）のは、この検証を成り立たせる
/// ためでもある。
const DEFAULT_COLORS: &[(TagColor, u32, u32)] = &[
    // (色, ライト, ダーク)
    (TagColor::Red, 0xB3261E, 0xFF8A80),
    (TagColor::Orange, 0x8A4B00, 0xF0B06A),
    (TagColor::Yellow, 0x6B5A00, 0xE8D264),
    (TagColor::Green, 0x136F2E, 0x6FD98A),
    (TagColor::Blue, 0x1A5FB4, 0x8AB8F0),
    (TagColor::Purple, 0x7A3E9D, 0xD9A6F2),
    (TagColor::Gray, 0x5A5A5A, 0xBDBDBD),
];

/// 解決済みの色表と、タグ機能そのものの可否。
///
/// 2 つを別に持つのが要点（モジュールドキュメント「ハイコントラストで止めるのは『色』だけ」）。
#[derive(Debug, Default)]
struct TagPalette {
    /// タグ色 → 描画色。**空＝色の丸を描かない**（ハイコントラスト・設定で無効）。
    colors: HashMap<TagColor, COLORREF>,
    /// タグ機能を使うか（設定 `[tags] enabled`）。ハイコントラストでは**落とさない**。
    enabled: bool,
}

/// 色表とタグストアの共有ハンドル。`WindowState` が 1 つ持ち、各モデルへ差した
/// [`TagDecorator`] とテーマ再適用が同じ実体を見る。
#[derive(Clone, Default)]
pub struct TagState {
    palette: Arc<RwLock<TagPalette>>,
    /// 付与の実体。`None` は「タグ機能そのものが配線されていない」（テスト等）。
    store: Option<Arc<TagManager>>,
}

impl TagState {
    pub fn new(store: Arc<TagManager>) -> Self {
        Self {
            palette: Arc::new(RwLock::new(TagPalette::default())),
            store: Some(store),
        }
    }

    /// 現在のテーマ・設定から色表を作り直す（テーマ再適用・設定変更から呼ぶ）。
    ///
    /// 付与そのものは触らない。色が変わっても付いているタグは変わらないので、
    /// 次の再描画で新しい色になる。
    pub fn refresh_colors(&self, tokens: &ColorTokens, config: &AppConfig) {
        let colors = build_colors(tokens, config);
        let enabled = config.tags_enabled();
        if let Ok(mut guard) = self.palette.write() {
            guard.colors = colors;
            guard.enabled = enabled;
        }
    }

    /// タグ機能が使えるか（設定 `[tags] enabled` と、ストアが配線されているか）。
    ///
    /// **ハイコントラストでは落とさない。** 止めるのは色の丸だけで、タグ名の表示・付与/解除・
    /// 管理は残す（モジュールドキュメント参照）。コンテキストメニューの「タグ」サブメニューを
    /// 出すかどうかはこれで決める。
    pub fn is_active(&self) -> bool {
        self.store.is_some() && self.palette.read().map(|g| g.enabled).unwrap_or(false)
    }

    /// メタデータ条件のルール（#2578）のうち、`item`（`scope` は `scope_witness`）へ効きうるものが
    /// あるか。タグ機能が無効（`[tags] enabled`）・ストア無しなら偽——装飾器が何も載せないので、
    /// 走査の需要にしない。一覧の全件走査を「値でタグが変わりうるファイルだけ」に絞るのに使う。
    pub fn metadata_rules_apply_to(&self, scope: Option<&str>, item: &FileItem) -> bool {
        self.is_active()
            && self
                .store
                .as_ref()
                .is_some_and(|s| s.metadata_rules_apply_to(scope, item))
    }

    /// メタデータ条件のルール（#2578）が 1 本でも有効か。タグ機能が無効・ストア無しなら偽。
    pub fn has_metadata_rules(&self) -> bool {
        self.is_active() && self.store.as_ref().is_some_and(|s| s.has_metadata_rules())
    }

    /// タグ色の実効描画色（バッジと同じ表）。色を出さないとき（ハイコントラスト・設定で無効）は
    /// `None`。詳細タブのチップの丸が引く（#1507）。
    pub fn color_for(&self, color: TagColor) -> Option<COLORREF> {
        self.palette.read().ok()?.colors.get(&color).copied()
    }

    /// 付与を読み書きするストア。タグ機能が配線されていなければ `None`。
    pub fn store(&self) -> Option<&Arc<TagManager>> {
        self.store.as_ref()
    }

    /// タグの集約ロケーション（`tag://{id}`）を表す行／ノードのアイコンへ焼く色
    /// （`0xRRGGBB`、#1771）。色を出さないときは `None`。
    ///
    /// **ツリーの「タグ」節の子と `tag://` の一覧の行が同じ色を出すための 1 か所。**
    /// 引くのは [`section_listing_icon`](crate::presentation::utils::section_listing_icon) だけで、
    /// ツリーと一覧はそこを通る。色の決定を 2 か所に持つと、片方だけダークの実効色を
    /// 当てた日にツリーと一覧で違う色が出る。
    ///
    /// 色はバッジ（#1317）とまったく同じ表（[`DEFAULT_COLORS`]）から引く。別に持つと、
    /// 行の右上の丸と一覧のアイコンで色がずれる。
    ///
    /// `None` になるのは 4 通り——タグのロケーションでない・定義に無い ID（開いたまま
    /// 削除した）・ハイコントラスト・設定で無効。呼び出し側はいずれも**素の値札アイコン**
    /// へ落とす。ハイコントラストで止めるのが色だけなのはバッジと同じ判断で、タグ名も
    /// ノードも消さない（モジュールドキュメント参照）。
    ///
    /// # 走査量
    ///
    /// 定義表を 1 度なめる（[`tag_display_name`](crate::infrastructure::tag_aggregate_filesystem::tag_display_name)
    /// と同じ形）。呼ばれるのはセクション見出しの一覧——`tag://` なら行数がタグ件数そのもの
    /// ——とツリーの「タグ」節の子だけで、10 万件ありうる通常のフォルダーはここへ来ない
    /// （`is_section_listing` が行を見る前に落とす, #1266）。
    pub fn icon_tint_for_location(&self, path: &str) -> Option<u32> {
        let VirtualPath::TagQuery { id } = VirtualPath::from_string(path) else {
            return None;
        };
        let store = self.store.as_ref()?;
        let id = TagId::new(id);
        let color = store.tags().into_iter().find(|t| t.id == id)?.color;
        let palette = self.palette.read().ok()?;
        palette.colors.get(&color).map(|c| colorref_to_rgb(*c))
    }

    /// モデル構築（`build_list_model`）時に差す装飾器を返す。`dir` はそのモデルが表示している
    /// ロケーションで、行の正規 URL を組むのに要る。
    pub fn decorator(&self, dir: VirtualPath) -> TagDecorator {
        TagDecorator {
            palette: self.palette.clone(),
            store: self.store.clone(),
            dir,
        }
    }
}

/// 付与済みタグを隅バッジと「タグ」列へ載せる [`RowDecorator`]（#1317）。
#[derive(Clone)]
pub struct TagDecorator {
    palette: Arc<RwLock<TagPalette>>,
    store: Option<Arc<TagManager>>,
    /// この装飾器が付いたモデルが表示しているロケーション。
    dir: VirtualPath,
}

impl RowDecorator for TagDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        self.decorate_with_metadata(item, None, roles);
    }

    /// メタデータ条件のルール（#2578）は、一覧モデルが走査で載せた値で評価する。`None`
    /// （未走査・値なし）ではそのルールは一致しない。
    fn decorate_with_metadata(
        &self,
        item: &FileItem,
        metadata: Option<&MetadataSortValues>,
        roles: &mut ItemRoles,
    ) {
        // `..` は隣のフォルダーの入口であって、このフォルダーの項目ではない（#865 / #479 と
        // 同じ判断）。親のパスが入っているので、付けると親のタグが子の行に出る。
        if item.file_type == FileType::ParentDir {
            return;
        }
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let Ok(palette) = self.palette.read() else {
            return;
        };
        if !palette.enabled {
            return; // 設定で無効（利用者自身のオプトアウト）。
        }
        // ここから先は正規 URL を 1 つ組む。付与が 1 件も無いあいだに来ないよう、
        // 先に安い判定で落としておく。
        if store.is_empty() {
            return;
        }
        let Some(key) = item_identity_key(&self.dir, item) else {
            return; // セクション見出しの配下など、覚えられない場所。
        };
        // 自動付与ルールの「場所」の限定は**祖先の証人**で判定する（#1455）。同一性キーで
        // 代用できないのは、Google Drive / Box のそれが祖先を持たない不透明 ID だから。
        // 階層パスの FS では所在と同じ値になるので、導出が 2 本走るのはクラウドのためだけ。
        let scope = scope_witness(&self.dir, item);
        // ルール由来（#1455）も含めて引く。手動付与とルールで別の口を通すと、片方だけ
        // バッジに出て片方が「タグ」列にしか出ない、といった食い違いが生まれる。
        let tags = store.tags_for_item(&key, scope.as_deref(), item, &|| metadata.cloned());
        if tags.is_empty() {
            return;
        }
        // 色の丸は色表があるときだけ。ハイコントラストでは空になるので描かないが、
        // 下の `tags_text` は**必ず**埋める——タグ名は非色覚的な手掛かりで、色を出せない
        // ときこそ要る（「タグ」列とインフォチップがここを読む）。
        for tag in &tags {
            if let Some(color) = palette.colors.get(&tag.color) {
                roles.overlays.push(RowOverlay {
                    kind: OverlayKind::Dot { color: color.0 },
                    corner: TAG_CORNER,
                    // 色だけで意味を伝えないための口（#479）。タグは利用者が名前を付けるので、
                    // 静的なメッセージ ID では表せない——インフォチップ（#896）は
                    // `tags_text` を読む。
                    label_key: None,
                });
            }
        }
        roles.tags_text = tags
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
    }
}

/// 現在のテーマトークンと設定から「タグ色 → 描画色」表を組む。
///
/// ハイコントラストでは常に空（引数の設定値によらない）。設定で無効なときも空。
fn build_colors(tokens: &ColorTokens, config: &AppConfig) -> HashMap<TagColor, COLORREF> {
    if !config.tags_enabled() {
        return HashMap::new();
    }
    DEFAULT_COLORS
        .iter()
        .filter_map(|(color, _, _)| palette_colorref(*color, tokens).map(|c| (*color, c)))
        .collect()
}

/// [`DEFAULT_COLORS`] から `color` の実効描画色を引く。ハイコントラストでは常に `None`
/// （タグ機能の有効/無効は問わない——呼び出し側がタグ以外の用途（タブの色帯 #1437）にも
/// 使うため、ここでは `tags_enabled` を見ない）。
pub fn palette_colorref(color: TagColor, tokens: &ColorTokens) -> Option<COLORREF> {
    if tokens.high_contrast {
        return None;
    }
    let dark = is_dark_surface(tokens.layer_fill_default);
    DEFAULT_COLORS
        .iter()
        .find(|(c, _, _)| *c == color)
        .map(|(_, light, dk)| to_colorref(if dark { *dk } else { *light }))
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

/// 下地が暗いか（#865 / #479 の同名関数と同じ判断。テーマの `mode` ではなく実際の下地の
/// 明るさで決める）。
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
    use crate::domain::config::TagConfig;
    use crate::domain::tag::TagId;
    use crate::presentation::theme::color_tokens::{AccentColors, SystemColors};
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

    fn dir() -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(r"C:\work"))
    }

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// タグを 2 つ定義し、`a.txt` へ両方付けた状態を作る。
    fn state_with_tags() -> (TagState, Arc<TagManager>, TagId, TagId) {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        let blue = store.create("あとで読む", TagColor::Blue).id;
        let key = item_identity_key(&dir(), &item("a.txt")).expect("導出できる");
        store.assign(&key, &red);
        store.assign(&key, &blue);
        let state = TagState::new(store.clone());
        state.refresh_colors(&tokens(false), &AppConfig::default());
        (state, store, red, blue)
    }

    fn decorate(state: &TagState, item: &FileItem) -> ItemRoles {
        let mut roles = ItemRoles::default();
        state.decorator(dir()).decorate(item, &mut roles);
        roles
    }

    #[test]
    fn default_colors_are_visible_on_both_themes() {
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            for (color, light, dk) in DEFAULT_COLORS {
                let fg = if dark { *dk } else { *light };
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "{color:?} の {} 用色 #{fg:06X} は下地 #{bg:06X} に対し {ratio:.2}:1 で {MIN_CONTRAST_RATIO}:1 未満",
                    if dark { "ダーク" } else { "ライト" },
                );
            }
        }
    }

    /// 色を足して描画色を忘れると、その色のタグだけ**静かにバッジが出なくなる**
    /// （`decorate` は色を引けないタグを読み飛ばす）。
    #[test]
    fn every_palette_color_has_a_drawing_color_and_they_are_distinct() {
        for color in TagColor::ALL {
            assert!(
                DEFAULT_COLORS.iter().any(|(c, _, _)| c == color),
                "{color:?} の描画色が無い"
            );
        }
        assert_eq!(DEFAULT_COLORS.len(), TagColor::ALL.len());
        for dark in [false, true] {
            let used: std::collections::HashSet<u32> = DEFAULT_COLORS
                .iter()
                .map(|(_, l, d)| if dark { *d } else { *l })
                .collect();
            assert_eq!(
                used.len(),
                DEFAULT_COLORS.len(),
                "同じ色を 2 つが使っている"
            );
        }
    }

    #[test]
    fn assigned_tags_reach_the_row_as_badges_and_column_text() {
        let (state, _, _, _) = state_with_tags();
        let roles = decorate(&state, &item("a.txt"));

        assert_eq!(roles.overlays.len(), 2);
        assert!(roles.overlays.iter().all(|o| o.corner == TAG_CORNER));
        assert_eq!(
            roles.overlays[0].kind,
            OverlayKind::Dot {
                color: to_colorref(DEFAULT_COLORS[0].1).0
            },
            "定義順の先頭（赤）が最初のバッジ"
        );
        // 列は付いているタグ全体を持つ（バッジは枠に収まるぶんしか描かれない）。
        assert_eq!(roles.tags_text, "作業中, あとで読む");

        // タグの付いていない項目は無装飾のまま。
        let untagged = decorate(&state, &item("b.txt"));
        assert!(untagged.overlays.is_empty());
        assert!(untagged.tags_text.is_empty());
    }

    /// バッジの隅は状態オーバーレイ（#479）と別。同じ隅だと Git 管理下のフォルダーで
    /// 重なって両方読めなくなる。
    #[test]
    fn tag_badges_avoid_the_overlay_status_corner() {
        assert_ne!(TAG_CORNER, OverlayCorner::BottomRight);
    }

    #[test]
    fn parent_dir_never_gets_a_badge() {
        let (state, store, red, _) = state_with_tags();
        // 親フォルダー自身にタグを付けたうえで、`..` 行に出ないことを見る。
        let parent_key = VirtualPath::from_physical(PathBuf::from(r"C:\work")).to_canonical_url();
        store.assign(&parent_key, &red);

        let parent = FileItem::new(
            "..".to_string(),
            PathBuf::from(r"C:\work"),
            FileType::ParentDir,
            0,
            None,
            0,
        );
        let roles = decorate(&state, &parent);
        assert!(roles.overlays.is_empty());
        assert!(roles.tags_text.is_empty());
    }

    /// #905: ハイコントラストでは独自色を混ぜない。**止めるのは色の丸だけ**で、タグ名・
    /// 「タグ」列・インフォチップ・付与メニューは残す。
    ///
    /// ここを 1 つのフラグにまとめると、ハイコントラスト利用者だけが非色覚的な手掛かりまで
    /// 失い、付与も管理もできなくなる（PR#1322 レビュー指摘）。
    #[test]
    fn high_contrast_drops_the_colored_dots_but_keeps_the_names() {
        let (state, _, _, _) = state_with_tags();
        state.refresh_colors(&hc_tokens(), &AppConfig::default());

        let roles = decorate(&state, &item("a.txt"));
        assert!(roles.overlays.is_empty(), "色の丸は描かない");
        assert_eq!(
            roles.tags_text, "作業中, あとで読む",
            "タグ名は残す（列とインフォチップが読む）"
        );
        assert!(
            state.is_active(),
            "付与/解除メニューはハイコントラストでも出す"
        );

        // 抜ければ、付け直さずに丸も出る。
        state.refresh_colors(&tokens(false), &AppConfig::default());
        assert_eq!(decorate(&state, &item("a.txt")).overlays.len(), 2);
    }

    /// タグ自身のアイコン色（#1771）は**タグごとに違う**。ここが同じ値を返すようになると、
    /// キャッシュキーを直しても別タグが同じ絵になる——決定点の段で固定しておく。
    #[test]
    fn icon_tint_differs_per_tag_color() {
        let (state, _store, red, blue) = state_with_tags();
        let r = state.icon_tint_for_location(&format!("tag://{red}"));
        let b = state.icon_tint_for_location(&format!("tag://{blue}"));
        assert_eq!(r, Some(0x00B3_261E), "赤タグ");
        assert_eq!(b, Some(0x001A_5FB4), "青タグ");
        assert_ne!(r, b);
    }

    /// 実効色はテーマで入れ替わる。バッジと同じ表を引くので、ライト固定で焼くと
    /// ダークで丸とアイコンの色が食い違う。
    #[test]
    fn icon_tint_follows_theme() {
        let (state, _store, red, _blue) = state_with_tags();
        let loc = format!("tag://{red}");
        assert_eq!(state.icon_tint_for_location(&loc), Some(0x00B3_261E));
        state.refresh_colors(&tokens(true), &AppConfig::default());
        assert_eq!(state.icon_tint_for_location(&loc), Some(0x00FF_8A80));
    }

    /// ハイコントラストでは色を出さない＝素の値札アイコンのまま（#1317 と同じ判断で、
    /// 止めるのは独自色だけ。ノードそのものは消さない）。
    #[test]
    fn icon_tint_is_none_on_high_contrast() {
        let (state, _store, red, _blue) = state_with_tags();
        state.refresh_colors(&hc_tokens(), &AppConfig::default());
        assert_eq!(state.icon_tint_for_location(&format!("tag://{red}")), None);
    }

    /// 設定でタグを切ったときも色を出さない。
    #[test]
    fn icon_tint_is_none_when_tags_disabled() {
        let (state, _store, red, _blue) = state_with_tags();
        let off = AppConfig {
            tags: Some(TagConfig {
                enabled: Some(false),
            }),
            ..AppConfig::default()
        };
        state.refresh_colors(&tokens(false), &off);
        assert_eq!(state.icon_tint_for_location(&format!("tag://{red}")), None);
    }

    /// タグのロケーションでない行と、定義に無い ID は色を持たない。**クラウドのブランド
    /// ロゴを単色に潰さない**ための関門でもある（同じ決定点をセクション見出しの一覧が通る）。
    #[test]
    fn icon_tint_is_none_for_unknown_or_non_tag_path() {
        let (state, _store, _red, _blue) = state_with_tags();
        for path in [
            "tag://nosuchtag",
            "tag://",
            r"C:\work\a.txt",
            "cloud://",
            "gdrive://root",
        ] {
            assert_eq!(state.icon_tint_for_location(path), None, "{path}");
        }
    }

    /// 設定 `[tags] enabled = false` は利用者自身のオプトアウトなので、こちらは全部止める。
    #[test]
    fn the_config_switch_turns_tags_off_entirely() {
        let (state, _, _, _) = state_with_tags();
        let off = AppConfig {
            tags: Some(TagConfig {
                enabled: Some(false),
            }),
            ..AppConfig::default()
        };
        state.refresh_colors(&tokens(false), &off);

        let roles = decorate(&state, &item("a.txt"));
        assert!(roles.overlays.is_empty());
        assert!(roles.tags_text.is_empty(), "名前も出さない");
        assert!(!state.is_active(), "メニューも出さない");
    }

    /// 設定オフはハイコントラストより強い（ハイコントラスト中に設定を切ったら全部止まる）。
    #[test]
    fn the_config_switch_wins_over_high_contrast() {
        let (state, _, _, _) = state_with_tags();
        let off = AppConfig {
            tags: Some(TagConfig {
                enabled: Some(false),
            }),
            ..AppConfig::default()
        };
        state.refresh_colors(&hc_tokens(), &off);

        assert!(decorate(&state, &item("a.txt")).tags_text.is_empty());
        assert!(!state.is_active());
    }

    #[test]
    fn light_and_dark_resolve_to_different_colors() {
        let light = build_colors(&tokens(false), &AppConfig::default());
        let dark = build_colors(&tokens(true), &AppConfig::default());
        assert_ne!(light.get(&TagColor::Red), dark.get(&TagColor::Red));
    }

    /// 装飾器が組むキーは**付与側と同じ関数**を通る。別々に導出すると、フラット ID の
    /// クラウド（#774）で「付けたのに出ない」になる。
    #[test]
    fn the_lookup_key_matches_the_one_used_when_assigning() {
        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        let gdrive = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let item = FileItem::new(
            "報告書.docx".to_string(),
            PathBuf::from("gdrive://abc123"),
            FileType::File,
            0,
            None,
            0,
        );
        // 付与側と同じ導出。
        let key = item_identity_key(&gdrive, &item).expect("Google Drive の項目");
        store.assign(&key, &tag);

        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());
        let mut roles = ItemRoles::default();
        state.decorator(gdrive).decorate(&item, &mut roles);
        assert_eq!(roles.overlays.len(), 1);
        assert_eq!(roles.tags_text, "作業中");
    }

    #[test]
    fn colorref_conversion_round_trips() {
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        for rgb in [0x000000, 0xFFFFFF, 0x8A4B00] {
            assert_eq!(colorref_to_rgb(to_colorref(rgb)), rgb);
        }
    }

    // ---- 自動付与ルール（#1455）----

    /// メタデータ条件のルールのタグは、走査済みの値を渡した行にだけ出る（#2578）。値を渡さない
    /// `decorate`（未走査）で出る、または値を渡しても出ないと落ちる。
    #[test]
    fn rule_badge_appears_with_scanned_metadata() {
        let store = Arc::new(TagManager::new());
        let red = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red,
            "*.jpg width:>1000",
            "",
            true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());
        assert!(state.has_metadata_rules());

        let values =
            MetadataSortValues::from(Arc::new(crate::domain::item_metadata::ItemMetadata {
                width: Some(2000),
                ..Default::default()
            }));
        let it = item("a.jpg");
        let mut with = ItemRoles::default();
        state
            .decorator(dir())
            .decorate_with_metadata(&it, Some(&values), &mut with);
        assert_eq!(with.tags_text, "大きい");
        assert_eq!(with.overlays.len(), 1);

        let mut without = ItemRoles::default();
        state
            .decorator(dir())
            .decorate_with_metadata(&it, None, &mut without);
        assert!(without.tags_text.is_empty(), "未走査は不一致");
        assert!(decorate(&state, &it).tags_text.is_empty());
    }

    /// タグ機能の無効（オプトアウト）では、メタデータ条件のルールがあっても走査の需要にしない。
    #[test]
    fn metadata_rules_are_not_demanded_when_tags_are_off() {
        let store = Arc::new(TagManager::new());
        let red = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "width:>1", "", true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());
        assert!(state.metadata_rules_apply_to(None, &item("a.jpg")));

        let mut config = AppConfig::default();
        config.tags = Some(crate::domain::config::TagConfig {
            enabled: Some(false),
        });
        state.refresh_colors(&tokens(false), &config);
        assert!(!state.has_metadata_rules());
        assert!(!state.metadata_rules_apply_to(None, &item("a.jpg")));
        assert!(!TagState::default().has_metadata_rules());
    }

    /// ルールで付いたタグも、手で付けたものと同じくバッジと「タグ」列に出る。装飾器が
    /// 手動付与だけを引いていると、ここが空になる。
    #[test]
    fn a_rule_tag_reaches_the_badge_and_the_column() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "*.bak", "", true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());

        let roles = decorate(&state, &item("report.bak"));
        assert_eq!(roles.tags_text, "作業中");
        assert_eq!(roles.overlays.len(), 1);

        // 条件に合わない行は無装飾のまま。
        assert!(decorate(&state, &item("report.txt")).tags_text.is_empty());
    }

    /// 付与が 1 件も無くてもルールは効く。装飾器の早期打ち切りが付与だけを見ていると、
    /// ここで黙って抜けてルールがまったく出ない。
    #[test]
    fn rules_work_even_with_an_empty_assignment_table() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "*.bak", "", true,
        )]);
        assert!(store.assigned_keys().is_empty(), "付与表は空");

        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());
        assert_eq!(decorate(&state, &item("a.bak")).tags_text, "作業中");
    }

    /// `[tags] enabled = false` は利用者自身のオプトアウトなので、ルール由来も止まる。
    #[test]
    fn the_opt_out_also_hides_rule_tags() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "*.bak", "", true,
        )]);
        let mut config = AppConfig::default();
        config.tags = Some(crate::domain::config::TagConfig {
            enabled: Some(false),
        });
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &config);

        let roles = decorate(&state, &item("a.bak"));
        assert!(roles.overlays.is_empty());
        assert!(roles.tags_text.is_empty());
    }

    /// ハイコントラストでの倒し方も手動付与と同じ——色の丸だけ落ち、タグ名は残る。
    #[test]
    fn high_contrast_keeps_the_name_of_a_rule_tag() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "*.bak", "", true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&hc_tokens(), &AppConfig::default());

        let roles = decorate(&state, &item("a.bak"));
        assert!(roles.overlays.is_empty(), "色の丸は描かない");
        assert_eq!(roles.tags_text, "作業中", "名前は残す");
    }

    /// `..` はルールでも装飾しない。親のパスが入っているので、条件に当たると親のタグが
    /// 子の行に出る（手動付与で塞いだのと同じ穴）。
    #[test]
    fn parent_dir_never_gets_a_rule_tag() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        // `..` の名前そのものに当たる条件を意図して置く。
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red,
            "type:folder",
            "",
            true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());

        let parent = FileItem::new(
            "..".to_string(),
            PathBuf::from(r"C:\work"),
            FileType::ParentDir,
            0,
            None,
            0,
        );
        let roles = decorate(&state, &parent);
        assert!(roles.overlays.is_empty());
        assert!(roles.tags_text.is_empty());
    }
}
