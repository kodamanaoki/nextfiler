//! 自前ポップアップメニューの寸法・配置・キーボード送りの**純粋ロジック**（#853）。
//!
//! ここには HWND も DC も出てこない。テキスト幅だけは DC が要るので測った値を
//! [`ItemMetrics::text_width`] として受け取り、以降の計算はすべてこの層で閉じる。
//! `TrackPopupMenu` が OS の中で持っていた「画面端で反転する」「画面より高いメニューを
//! スクロールさせる」「区切り線と無効項目を跨いで ↑↓ を送る」を自前で持ち直す部分なので、
//! 実機でしか確かめられない描画から切り離して単体テストの対象にする。

use windows::Win32::Foundation::RECT;

/// 96 DPI 基準の論理ピクセル値を `dpi` へ換算する。
fn scale(dpi: u32, value: i32) -> i32 {
    value * dpi as i32 / 96
}

/// ポップアップの寸法トークン（すべて device px。[`Metrics::for_dpi`] が唯一の作り方）。
///
/// 論理値は Windows 11 のコンテキストメニューの実測に合わせている。角丸 8px の外形と、
/// 項目 1 段 32px・アイコン列 16px・テキスト開始 40px という内訳がその要点。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Metrics {
    /// ウィンドウ端から項目矩形までの左右の余白。ホバーの角丸バックプレートがここに収まる。
    pub pad_x: i32,
    /// ウィンドウ端から最初/最後の項目までの上下の余白。
    pub pad_y: i32,
    /// 通常項目 1 段の高さ。
    pub item_height: i32,
    /// 区切り線 1 段の高さ（線そのものは中央に 1px）。
    pub separator_height: i32,
    /// アイコン（グリフ）の一辺。
    pub icon_size: i32,
    /// 項目矩形の左端からアイコン左端までの距離。
    pub icon_left: i32,
    /// 項目矩形の左端からテキスト左端までの距離。
    pub text_left: i32,
    /// テキスト右端から項目矩形の右端（サブメニュー矢印があればその左端）までの距離。
    pub text_right_pad: i32,
    /// サブメニュー矢印が取る幅。持たない項目では 0 として扱う。
    pub submenu_arrow: i32,
    /// 文言とショートカット表記（`\t` 以降、[`split_shortcut`]）の最小の間隔。
    pub shortcut_gap: i32,
    /// ウィンドウの最小幅。項目が短くても細くなりすぎないようにする。
    pub min_width: i32,
    /// テキストに許す最大幅。これを超える文言は省略記号で切る。
    pub max_text_width: i32,
    /// ウィンドウ外形の角丸半径（DWM へ渡す値ではなく、自前で塗る側の半径）。
    pub corner_radius: i32,
    /// ホバー/選択バックプレートの角丸半径。
    pub item_radius: i32,
    /// スクロール時に上下へ出る矢印帯の高さ。
    pub scroll_arrow_height: i32,
}

impl Metrics {
    /// 96 DPI 基準の論理値。
    const PAD_X: i32 = 4;
    const PAD_Y: i32 = 4;
    const ITEM_HEIGHT: i32 = 32;
    const SEPARATOR_HEIGHT: i32 = 9;
    const ICON_SIZE: i32 = 16;
    const ICON_LEFT: i32 = 12;
    const TEXT_LEFT: i32 = 40;
    const TEXT_RIGHT_PAD: i32 = 16;
    const SUBMENU_ARROW: i32 = 16;
    const SHORTCUT_GAP: i32 = 32;
    const MIN_WIDTH: i32 = 120;
    const MAX_TEXT_WIDTH: i32 = 400;
    const CORNER_RADIUS: i32 = 8;
    const ITEM_RADIUS: i32 = 4;
    const SCROLL_ARROW_HEIGHT: i32 = 16;

    pub(crate) fn for_dpi(dpi: u32) -> Self {
        Self {
            pad_x: scale(dpi, Self::PAD_X),
            pad_y: scale(dpi, Self::PAD_Y),
            item_height: scale(dpi, Self::ITEM_HEIGHT),
            separator_height: scale(dpi, Self::SEPARATOR_HEIGHT),
            icon_size: scale(dpi, Self::ICON_SIZE),
            icon_left: scale(dpi, Self::ICON_LEFT),
            text_left: scale(dpi, Self::TEXT_LEFT),
            text_right_pad: scale(dpi, Self::TEXT_RIGHT_PAD),
            submenu_arrow: scale(dpi, Self::SUBMENU_ARROW),
            shortcut_gap: scale(dpi, Self::SHORTCUT_GAP),
            min_width: scale(dpi, Self::MIN_WIDTH),
            max_text_width: scale(dpi, Self::MAX_TEXT_WIDTH),
            corner_radius: scale(dpi, Self::CORNER_RADIUS),
            item_radius: scale(dpi, Self::ITEM_RADIUS),
            scroll_arrow_height: scale(dpi, Self::SCROLL_ARROW_HEIGHT),
        }
    }
}

/// レイアウト計算に要る項目 1 つぶんの情報。文言そのものは要らない（幅だけ）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct ItemMetrics {
    /// 区切り線か。真なら高さが変わり、選択もできない。
    pub separator: bool,
    /// サブメニューを持つか。真なら右端に矢印ぶんの幅を確保する。
    pub has_submenu: bool,
    /// 実測したテキスト幅（device px）。ショートカット表記を持つ項目では `\t` より前の部分。
    pub text_width: i32,
    /// 実測したショートカット表記（`\t` 以降）の幅。持たない項目は 0。
    pub shortcut_width: i32,
}

/// 項目の文言を、表示名とショートカット表記（`\t` 以降）に分ける。
///
/// Win32 のメニューと同じ書式で、`"新しいフォルダー\tK"` のキー表記は右端へ揃えて描く
/// （コマンドバーの「…」、#2372）。`\t` が無い・`\t` 以降が空なら表記は `None`。
/// 分けずに 1 本で描くと `DrawText` はタブを詰めて描き、`新しいフォルダーK` と名前に
/// 貼り付いて見える。
pub(crate) fn split_shortcut(label: &str) -> (&str, Option<&str>) {
    match label.split_once('\t') {
        Some((name, keys)) if !keys.is_empty() => (name, Some(keys)),
        Some((name, _)) => (name, None),
        None => (label, None),
    }
}

/// 計算済みのレイアウト。座標は**コンテンツ空間**（スクロール量を足す前）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PopupLayout {
    /// ウィンドウ幅。
    pub width: i32,
    /// ウィンドウ高さ。スクロールするときは上限に張り付く。
    pub height: i32,
    /// 全項目を収めるのに要る高さ（上下パディング込み）。
    pub content_height: i32,
    /// 各項目のコンテンツ空間での上端。
    pub tops: Vec<i32>,
    /// 各項目の高さ。
    pub heights: Vec<i32>,
    /// 画面に収まらずスクロールが要るか。
    pub scrollable: bool,
    /// スクロール量の上限（0..=max_scroll）。
    pub max_scroll: i32,
}

impl PopupLayout {
    /// 項目が実際に描かれる帯（スクロール矢印を除いたクライアント領域）の高さ。
    pub fn viewport_height(&self, m: Metrics) -> i32 {
        if self.scrollable {
            (self.height - m.scroll_arrow_height * 2).max(0)
        } else {
            self.height
        }
    }

    /// クライアント座標の帯の上端（スクロール時は上矢印のぶん下がる）。
    pub fn viewport_top(&self, m: Metrics) -> i32 {
        if self.scrollable {
            m.scroll_arrow_height
        } else {
            0
        }
    }
}

/// 項目の並びとテキスト幅からレイアウトを決める。
///
/// `max_height` はウィンドウ高さの上限。これを超えるとスクロール扱いになる。ルートでは
/// [`root_max_height`]（除外矩形が無ければ作業領域の高さ）、サブメニューでは作業領域の高さが来る。
pub(crate) fn compute_layout(items: &[ItemMetrics], m: Metrics, max_height: i32) -> PopupLayout {
    let mut width = m.min_width;
    for item in items {
        if item.separator {
            continue;
        }
        let arrow = if item.has_submenu { m.submenu_arrow } else { 0 };
        let need = m.pad_x * 2
            + m.text_left
            + item.text_width.min(m.max_text_width)
            + if item.shortcut_width > 0 {
                m.shortcut_gap + item.shortcut_width
            } else {
                0
            }
            + m.text_right_pad
            + arrow;
        width = width.max(need);
    }

    let mut tops = Vec::with_capacity(items.len());
    let mut heights = Vec::with_capacity(items.len());
    let mut y = m.pad_y;
    for item in items {
        let h = if item.separator {
            m.separator_height
        } else {
            m.item_height
        };
        tops.push(y);
        heights.push(h);
        y += h;
    }
    let content_height = y + m.pad_y;

    // 上限は最低でも矢印 2 本ぶん + 1 段は残す（極端に低い作業領域で高さが負にならないように）。
    let floor = m.scroll_arrow_height * 2 + m.item_height;
    let limit = max_height.max(floor);
    if content_height <= limit {
        return PopupLayout {
            width,
            height: content_height,
            content_height,
            tops,
            heights,
            scrollable: false,
            max_scroll: 0,
        };
    }
    let viewport = (limit - m.scroll_arrow_height * 2).max(0);
    PopupLayout {
        width,
        height: limit,
        content_height,
        tops,
        heights,
        scrollable: true,
        max_scroll: (content_height - viewport).max(0),
    }
}

/// クライアント座標のヒットテスト結果。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Hit {
    /// 上スクロール矢印の帯。
    ScrollUp,
    /// 下スクロール矢印の帯。
    ScrollDown,
    /// 表示順 `index` の項目（区切り線・無効項目も含む。可否は呼び出し側が見る）。
    Item(usize),
    /// どれでもない（パディング部分）。
    None,
}

/// クライアント座標 `y` がどこを指すか。`scroll` は現在のスクロール量。
pub(crate) fn hit_test(layout: &PopupLayout, m: Metrics, y: i32, scroll: i32) -> Hit {
    if layout.scrollable {
        if y < m.scroll_arrow_height {
            return Hit::ScrollUp;
        }
        if y >= layout.height - m.scroll_arrow_height {
            return Hit::ScrollDown;
        }
    }
    let content_y = y - layout.viewport_top(m) + scroll;
    for (i, (&top, &h)) in layout.tops.iter().zip(&layout.heights).enumerate() {
        if content_y >= top && content_y < top + h {
            return Hit::Item(i);
        }
    }
    Hit::None
}

/// 選択できる項目のうち、`current` の次（`forward`）／前を返す。端では反対側へ回り込む。
///
/// `selectable` は「区切り線でなく、かつ有効」。選べる項目が 1 つも無ければ `None`。
pub(crate) fn step_selection(
    selectable: &[bool],
    current: Option<usize>,
    forward: bool,
) -> Option<usize> {
    let n = selectable.len();
    if n == 0 || !selectable.iter().any(|&s| s) {
        return None;
    }
    // 未選択からは、前方なら先頭・後方なら末尾から探し始める。
    let start = match current {
        Some(i) => i,
        None => {
            if forward {
                n - 1
            } else {
                0
            }
        }
    };
    for step in 1..=n {
        let i = if forward {
            (start + step) % n
        } else {
            (start + n - step % n) % n
        };
        if selectable[i] {
            return Some(i);
        }
    }
    None
}

/// 選択できる最初／最後の項目（Home / End）。
pub(crate) fn edge_selection(selectable: &[bool], first: bool) -> Option<usize> {
    if first {
        selectable.iter().position(|&s| s)
    } else {
        selectable.iter().rposition(|&s| s)
    }
}

/// 項目のアクセラレータ文字。
///
/// 文言の `&` の直後の 1 文字（`開く(&O)` なら `O`）。`&&` はリテラルの `&` なので飛ばす。
/// `&` を持たない文言は先頭の 1 文字を使う（区切り線など文言が空なら `None`）。
pub(crate) fn mnemonic(label: &str) -> Option<char> {
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            continue;
        }
        match chars.peek() {
            // `&&` は表示上の `&` 1 文字。アクセラレータではないので読み飛ばす。
            Some('&') => {
                chars.next();
            }
            Some(&next) => return Some(next),
            None => break,
        }
    }
    label.chars().next()
}

/// アクセラレータが `ch` に一致する項目を `after` の次から巡回して探す。
///
/// 大小の違いは畳む（`to_lowercase`）。同じ文字で複数当たるときは押すたびに次の候補へ回る。
pub(crate) fn find_by_mnemonic(
    labels: &[String],
    selectable: &[bool],
    ch: char,
    after: Option<usize>,
) -> Option<usize> {
    let n = labels.len();
    if n == 0 {
        return None;
    }
    let want: Vec<char> = ch.to_lowercase().collect();
    let start = after.map_or(0, |i| i + 1);
    for step in 0..n {
        let i = (start + step) % n;
        if !selectable.get(i).copied().unwrap_or(false) {
            continue;
        }
        let key: Vec<char> = mnemonic(&labels[i])
            .into_iter()
            .flat_map(|c| c.to_lowercase())
            .collect();
        if key == want {
            return Some(i);
        }
    }
    None
}

/// ルートポップアップの左上位置（スクリーン座標）を決める。
///
/// カーソル位置の右下へ置き、右／下で作業領域を越えるときは反対側へ**反転**させる
/// （Explorer と同じ。単に内側へ寄せるとカーソルがメニューの下に隠れる）。反転しても
/// 収まらないときは作業領域の内側へクランプする。
///
/// `exclude` は**覆ってはいけない矩形**（`TrackPopupMenuEx` の `TPMPARAMS.rcExclude` 相当、#2558）。
/// ドロップダウンのように anchor が押したコントロールの下端にあるとき、上へ反転する基準を
/// anchor ではなくその上端にする。anchor 基準のままだとポップアップの下端がコントロールの
/// 下端に揃って重なり、押下で開くドライブバーでは**開いた押下の離しが項目の上に落ちて**
/// 押しただけで項目が実行される。高さは [`root_max_height`] で上下の広い側に収めておくこと
/// （収まっていないとクランプで結局重なる）。
pub(crate) fn place_root(
    anchor: (i32, i32),
    size: (i32, i32),
    work: RECT,
    exclude: Option<RECT>,
) -> (i32, i32) {
    let (w, h) = size;
    let mut x = anchor.0;
    let mut y = anchor.1;
    if x + w > work.right {
        x = anchor.0 - w;
    }
    if y + h > work.bottom {
        y = exclude.map_or(anchor.1, |r| r.top) - h;
    }
    (
        x.clamp(work.left, (work.right - w).max(work.left)),
        y.clamp(work.top, (work.bottom - h).max(work.top)),
    )
}

/// ルートポップアップに許す高さの上限（device px）。これを超えるメニューはスクロールさせる。
///
/// 除外矩形が無ければ作業領域の高さ。あれば、その下と上の余白のうち広い側の高さ——
/// [`place_root`] は下に収まらないときだけ上へ出すので、上限が広い側に収まっていれば
/// どちらへ出ても除外矩形に重ならない（#2558）。除外矩形が作業領域をほぼ塞いで両側とも
/// 余白が無いときは、重なりを避けようがないので作業領域の高さへ戻す。広い側でも
/// [`compute_layout`] の下限（矢印帯 2 本＋1 段）に満たないときは下限が勝つので、そこでも
/// 重なりうる（島 1 つぶんの高さでは広い側が作業領域の半分を下回らないので、ドライブバーでは
/// 起きない）。
pub(crate) fn root_max_height(work: RECT, exclude: Option<RECT>) -> i32 {
    let full = work.bottom - work.top;
    let Some(r) = exclude else {
        return full;
    };
    let side = (work.bottom - r.bottom).max(r.top - work.top);
    if side > 0 { side.min(full) } else { full }
}

/// サブメニューの左上位置（スクリーン座標）を決める。
///
/// 親項目の右隣へ出し、右で収まらないときは親の左側へ反転する。縦は親項目の上端に
/// 最初の項目が並ぶよう `pad_y` ぶん持ち上げ、下端で溢れるぶんだけ上へ寄せる。
pub(crate) fn place_submenu(
    parent_window: RECT,
    item_top: i32,
    size: (i32, i32),
    pad_y: i32,
    work: RECT,
) -> (i32, i32) {
    let (w, h) = size;
    let mut x = parent_window.right;
    if x + w > work.right {
        x = parent_window.left - w;
    }
    let mut y = item_top - pad_y;
    if y + h > work.bottom {
        y = work.bottom - h;
    }
    (
        x.clamp(work.left, (work.right - w).max(work.left)),
        y.clamp(work.top, (work.bottom - h).max(work.top)),
    )
}

/// キーボードで `index` を選んだときに必要なスクロール量（現在値 `scroll` からの補正後の値）。
///
/// 両端では上下パディングぶんだけ余分に送って端へ吸着させる。項目の縁でちょうど止めると、
/// 先頭/末尾を選んでいるのに 4px の余白が隠れたままになり「まだ先がある」ように見える。
pub(crate) fn scroll_to_reveal(layout: &PopupLayout, m: Metrics, index: usize, scroll: i32) -> i32 {
    if !layout.scrollable {
        return 0;
    }
    let (Some(&top), Some(&h)) = (layout.tops.get(index), layout.heights.get(index)) else {
        return scroll;
    };
    let viewport = layout.viewport_height(m);
    let mut next = scroll;
    if top < next {
        next = if top <= m.pad_y { 0 } else { top };
    }
    if top + h > next + viewport {
        next = top + h - viewport;
        if next >= layout.max_scroll - m.pad_y {
            next = layout.max_scroll;
        }
    }
    next.clamp(0, layout.max_scroll)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DPI: u32 = 96;

    fn item(text_width: i32) -> ItemMetrics {
        ItemMetrics {
            separator: false,
            has_submenu: false,
            text_width,
            shortcut_width: 0,
        }
    }

    /// ショートカット表記は `\t` で分かれ、空の表記は無いものとして扱う（#2372）。
    #[test]
    fn split_shortcut_separates_keys_after_tab() {
        assert_eq!(
            split_shortcut("新しいフォルダー\tK"),
            ("新しいフォルダー", Some("K"))
        );
        assert_eq!(
            split_shortcut("削除\tD / Delete"),
            ("削除", Some("D / Delete"))
        );
        assert_eq!(split_shortcut("すべて選択"), ("すべて選択", None));
        assert_eq!(split_shortcut("名前\t"), ("名前", None));
    }

    /// ショートカット表記の幅と間隔ぶんだけ広くなる。忘れると表記が文言に重なる（#2372）。
    #[test]
    fn shortcut_reserves_room_after_the_label() {
        let m = Metrics::for_dpi(DPI);
        let plain = compute_layout(&[item(300)], m, 1000);
        let with_keys = compute_layout(
            &[ItemMetrics {
                shortcut_width: 50,
                ..item(300)
            }],
            m,
            1000,
        );
        assert_eq!(with_keys.width - plain.width, m.shortcut_gap + 50);
    }

    fn separator() -> ItemMetrics {
        ItemMetrics {
            separator: true,
            ..Default::default()
        }
    }

    fn work(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn width_follows_the_widest_item_and_never_goes_below_the_minimum() {
        let m = Metrics::for_dpi(DPI);
        // 短い項目だけなら最小幅。
        let narrow = compute_layout(&[item(10), item(20)], m, 1000);
        assert_eq!(narrow.width, m.min_width);

        // 一番広い項目が最小幅を超えたらそれに合わせる。
        let wide = compute_layout(&[item(10), item(300)], m, 1000);
        assert_eq!(
            wide.width,
            m.pad_x * 2 + m.text_left + 300 + m.text_right_pad
        );

        // 区切り線は幅に効かない（テキストを持たないので効かせると最小幅を割る計算になる）。
        let with_sep = compute_layout(&[separator(), item(300)], m, 1000);
        assert_eq!(with_sep.width, wide.width);
    }

    #[test]
    fn submenu_items_reserve_room_for_the_arrow() {
        let m = Metrics::for_dpi(DPI);
        let plain = compute_layout(&[item(300)], m, 1000);
        let sub = compute_layout(
            &[ItemMetrics {
                has_submenu: true,
                ..item(300)
            }],
            m,
            1000,
        );
        // 矢印ぶんだけ広い。ここを忘れると矢印が文字に重なる。
        assert_eq!(sub.width - plain.width, m.submenu_arrow);
    }

    #[test]
    fn text_wider_than_the_cap_stops_growing_the_window() {
        let m = Metrics::for_dpi(DPI);
        let capped = compute_layout(&[item(m.max_text_width * 3)], m, 1000);
        assert_eq!(
            capped.width,
            m.pad_x * 2 + m.text_left + m.max_text_width + m.text_right_pad
        );
    }

    #[test]
    fn heights_stack_in_order_with_separators_taking_less() {
        let m = Metrics::for_dpi(DPI);
        let l = compute_layout(&[item(10), separator(), item(10)], m, 1000);
        assert_eq!(
            l.tops,
            vec![
                m.pad_y,
                m.pad_y + m.item_height,
                m.pad_y + m.item_height + m.separator_height
            ]
        );
        assert_eq!(
            l.heights,
            vec![m.item_height, m.separator_height, m.item_height]
        );
        assert_eq!(
            l.content_height,
            m.pad_y * 2 + m.item_height * 2 + m.separator_height
        );
        assert!(!l.scrollable);
        assert_eq!(l.height, l.content_height);
    }

    #[test]
    fn a_menu_taller_than_the_work_area_becomes_scrollable() {
        let m = Metrics::for_dpi(DPI);
        let items: Vec<ItemMetrics> = (0..40).map(|_| item(10)).collect();
        let max_height = 300;
        let l = compute_layout(&items, m, max_height);

        assert!(
            l.scrollable,
            "40 段 = {}px は 300px に収まらない",
            l.content_height
        );
        assert_eq!(l.height, max_height);
        // 見える帯は矢印 2 本ぶん狭い。ここを content_height 側で引くと最下段へ辿り着けない。
        assert_eq!(l.viewport_height(m), max_height - m.scroll_arrow_height * 2);
        assert_eq!(l.max_scroll, l.content_height - l.viewport_height(m));
    }

    #[test]
    fn hit_test_maps_client_y_to_items_and_scroll_arrows() {
        let m = Metrics::for_dpi(DPI);
        let l = compute_layout(&[item(10), separator(), item(10)], m, 1000);

        // 上下パディングはどの項目でもない。
        assert_eq!(hit_test(&l, m, 0, 0), Hit::None);
        assert_eq!(hit_test(&l, m, m.pad_y, 0), Hit::Item(0));
        assert_eq!(hit_test(&l, m, m.pad_y + m.item_height, 0), Hit::Item(1));
        assert_eq!(hit_test(&l, m, l.content_height - 1, 0), Hit::None);

        // スクロールする版では矢印帯が上下を占め、項目はスクロール量ぶんずれる。
        let many: Vec<ItemMetrics> = (0..40).map(|_| item(10)).collect();
        let s = compute_layout(&many, m, 300);
        assert_eq!(hit_test(&s, m, 0, 0), Hit::ScrollUp);
        assert_eq!(hit_test(&s, m, s.height - 1, 0), Hit::ScrollDown);
        // 矢印帯の直下はまだ上パディング。最初の項目はその 1 段あと。
        assert_eq!(hit_test(&s, m, m.scroll_arrow_height, 0), Hit::None);
        assert_eq!(
            hit_test(&s, m, m.scroll_arrow_height + m.pad_y, 0),
            Hit::Item(0)
        );
        // 1 段ぶんスクロールすれば、同じ位置が次の項目になる。
        assert_eq!(
            hit_test(&s, m, m.scroll_arrow_height + m.pad_y, m.item_height),
            Hit::Item(1)
        );
    }

    #[test]
    fn arrow_keys_skip_separators_and_disabled_items_and_wrap() {
        // [有効, 区切り, 無効, 有効]
        let selectable = [true, false, false, true];
        assert_eq!(step_selection(&selectable, Some(0), true), Some(3));
        assert_eq!(
            step_selection(&selectable, Some(3), true),
            Some(0),
            "末尾から先頭へ回る"
        );
        assert_eq!(step_selection(&selectable, Some(3), false), Some(0));
        assert_eq!(
            step_selection(&selectable, Some(0), false),
            Some(3),
            "先頭から末尾へ回る"
        );
        // 未選択からは ↓ で先頭・↑ で末尾。
        assert_eq!(step_selection(&selectable, None, true), Some(0));
        assert_eq!(step_selection(&selectable, None, false), Some(3));
    }

    #[test]
    fn arrow_keys_do_nothing_when_no_item_can_be_selected() {
        // 「貼り付け（無効）」だけのような、選べる項目が 1 つも無いメニュー。
        // ここで回り込みを止めないと無限ループになる。
        let selectable = [false, false];
        assert_eq!(step_selection(&selectable, None, true), None);
        assert_eq!(step_selection(&selectable, Some(0), false), None);
        assert_eq!(edge_selection(&selectable, true), None);
    }

    #[test]
    fn home_and_end_land_on_the_first_and_last_selectable_item() {
        let selectable = [false, true, false, true, false];
        assert_eq!(edge_selection(&selectable, true), Some(1));
        assert_eq!(edge_selection(&selectable, false), Some(3));
    }

    #[test]
    fn the_mnemonic_is_the_letter_after_the_ampersand() {
        // 文言は i18n カタログどおり `開く(&O)` の形。ここで `&` を読まずに先頭文字を採ると、
        // 日本語 UI ではアクセラレータが全部「開」「コ」…になって用を成さない。
        assert_eq!(mnemonic("開く(&O)"), Some('O'));
        assert_eq!(mnemonic("&New"), Some('N'));
        // `&&` は表示上の `&` 1 文字。アクセラレータではないので次の `&` を見る。
        assert_eq!(mnemonic("A && B (&C)"), Some('C'));
        // `&` を持たない文言は先頭文字（ユーザー定義コマンド名など素のラベル）。
        assert_eq!(mnemonic("フルパス"), Some('フ'));
        assert_eq!(mnemonic(""), None);
        // 末尾の裸の `&` は指す文字が無いので先頭文字へ落ちる。
        assert_eq!(mnemonic("末尾&"), Some('末'));
    }

    #[test]
    fn typing_a_letter_cycles_through_the_items_with_that_mnemonic() {
        let labels: Vec<String> = ["開く(&O)", "コピー(&C)", "切り取り(&T)", "コピー先(&C)"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let selectable = [true, true, true, true];
        assert_eq!(find_by_mnemonic(&labels, &selectable, 'c', None), Some(1));
        // 同じ文字をもう一度押すと次の候補へ。
        assert_eq!(
            find_by_mnemonic(&labels, &selectable, 'c', Some(1)),
            Some(3)
        );
        // 末尾まで行ったら先頭へ回る。
        assert_eq!(
            find_by_mnemonic(&labels, &selectable, 'c', Some(3)),
            Some(1)
        );
        // 大小は畳む。
        assert_eq!(find_by_mnemonic(&labels, &selectable, 'C', None), Some(1));
        // 当たらない文字。
        assert_eq!(find_by_mnemonic(&labels, &selectable, 'z', None), None);
    }

    #[test]
    fn typing_skips_disabled_items() {
        let labels: Vec<String> = ["コピー(&C)", "コピー先(&C)"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // 先頭が無効なら次の候補へ飛ぶ（無効項目へフォーカスを置くと Enter が無反応になる）。
        assert_eq!(
            find_by_mnemonic(&labels, &[false, true], 'c', None),
            Some(1)
        );
    }

    #[test]
    fn the_popup_flips_instead_of_sliding_when_it_would_leave_the_work_area() {
        let w = work(0, 0, 1000, 800);
        // 余裕があるならカーソルの右下。
        assert_eq!(place_root((100, 100), (200, 300), w, None), (100, 100));
        // 右で溢れるならカーソルの左へ反転する（ずらすだけだとカーソルが覆われる）。
        assert_eq!(place_root((950, 100), (200, 300), w, None), (750, 100));
        // 下で溢れるならカーソルの上へ反転する。
        assert_eq!(place_root((100, 700), (200, 300), w, None), (100, 400));
        // 反転しても入らないときは作業領域の内側へクランプする。
        assert_eq!(place_root((100, 100), (200, 900), w, None), (100, 0));
    }

    #[test]
    fn the_popup_respects_a_work_area_that_does_not_start_at_the_origin() {
        // 副モニターが左や上にある配置（負の座標）でクランプが効くこと。
        let w = work(-1920, -100, 0, 980);
        assert_eq!(place_root((-100, 900), (200, 300), w, None), (-300, 600));
        assert_eq!(place_root((-1900, -90), (200, 300), w, None), (-1900, -90));
    }

    /// 作業領域の下端近くにある島（ドライブバー）と、その下端左の anchor。
    const ISLAND: RECT = RECT {
        left: 100,
        top: 650,
        right: 300,
        bottom: 700,
    };

    #[test]
    fn flipping_up_clears_the_exclude_rect() {
        let w = work(0, 0, 1000, 800);
        // 下に入らないので上へ出す。基準は anchor（島の下端）ではなく島の上端（#2558）。
        // anchor 基準の 400 だと下端 700 が島の下端に揃い、島を丸ごと覆う。
        assert_eq!(
            place_root((100, 700), (200, 300), w, Some(ISLAND)),
            (100, 350)
        );
    }

    #[test]
    fn fitting_below_ignores_the_exclude_rect() {
        let w = work(0, 0, 1000, 800);
        // 下に収まるなら除外矩形があっても直下のまま。
        assert_eq!(
            place_root((100, 700), (200, 100), w, Some(ISLAND)),
            (100, 700)
        );
    }

    #[test]
    fn root_max_height_takes_the_larger_side_of_the_exclude_rect() {
        let w = work(0, 0, 1000, 800);
        assert_eq!(root_max_height(w, None), 800);
        // 下 100 / 上 650 なら上の 650。
        assert_eq!(root_max_height(w, Some(ISLAND)), 650);
        // 上端近くの島なら下の側。
        let near_top = work(100, 20, 300, 70);
        assert_eq!(root_max_height(w, Some(near_top)), 730);
        // 島が作業領域を塞いで両側とも余白が無いときは作業領域の高さへ戻す。
        assert_eq!(root_max_height(w, Some(work(0, 0, 1000, 800))), 800);
    }

    #[test]
    fn a_tall_menu_stays_off_the_exclude_rect() {
        let w = work(0, 0, 1000, 800);
        for island in [ISLAND, work(100, 20, 300, 70), work(100, 380, 300, 430)] {
            // 作業領域より高いメニューも、上限で切った高さなら島に重ならない。
            let h = 2000.min(root_max_height(w, Some(island)));
            let anchor = (island.left, island.bottom);
            let (_, y) = place_root(anchor, (200, h), w, Some(island));
            assert!(
                y + h <= island.top || y >= island.bottom,
                "島 {:?} に重なった: y={y} h={h}",
                (island.top, island.bottom)
            );
        }
    }

    #[test]
    fn submenus_open_to_the_right_and_flip_to_the_left_when_blocked() {
        let w = work(0, 0, 1000, 800);
        let parent = work(700, 100, 900, 400);
        // 右に入るならそのまま。縦は親項目の上端 - pad_y。
        assert_eq!(place_submenu(parent, 200, (80, 200), 4, w), (900, 196));
        // 右に入らないなら親の左へ。
        assert_eq!(place_submenu(parent, 200, (300, 200), 4, w), (400, 196));
        // 下端で溢れるぶんは上へ寄せる。
        assert_eq!(place_submenu(parent, 700, (80, 200), 4, w), (900, 600));
    }

    #[test]
    fn keyboard_selection_scrolls_the_item_into_view() {
        let m = Metrics::for_dpi(DPI);
        let items: Vec<ItemMetrics> = (0..40).map(|_| item(10)).collect();
        let l = compute_layout(&items, m, 300);

        // 先頭付近は動かない。
        assert_eq!(scroll_to_reveal(&l, m, 0, 0), 0);
        // 末尾を選んだら下端に合わせて上限まで送る（下パディングぶんは端へ吸着させる）。
        assert_eq!(scroll_to_reveal(&l, m, 39, 0), l.max_scroll);
        // 上へ戻ると先頭まで戻す（上パディングを隠したまま止めない）。
        assert_eq!(scroll_to_reveal(&l, m, 0, l.max_scroll), 0);
        // 中ほどの項目は必要なぶんだけ送る（端への吸着はしない）。
        let middle = scroll_to_reveal(&l, m, 20, 0);
        assert_eq!(middle, l.tops[20] + l.heights[20] - l.viewport_height(m));
        assert!(middle > 0 && middle < l.max_scroll);
        // スクロールしないメニューでは常に 0。
        let short = compute_layout(&[item(10)], m, 1000);
        assert_eq!(scroll_to_reveal(&short, m, 0, 0), 0);
    }

    #[test]
    fn metrics_scale_with_dpi() {
        let m96 = Metrics::for_dpi(96);
        let m192 = Metrics::for_dpi(192);
        assert_eq!(m192.item_height, m96.item_height * 2);
        assert_eq!(m192.corner_radius, m96.corner_radius * 2);
        assert_eq!(m192.text_left, m96.text_left * 2);
    }
}
