//! フォント 1 世代ぶんのラベルのレイアウト値——行高（#1624）と中間省略の結果（#1625）。
//!
//! どちらも「今選ばれているフォントで実測した値」で、フォントが変わった瞬間に無効になる。
//! 行高だけを裸の `i32` で持ち回っていた頃は更新箇所が 2 つで済んでいたが、そこへ省略結果の
//! キャッシュを足すと**片方だけ更新し忘れる**余地が生まれる。古い省略結果は「幅に収まる形へ
//! 詰めたはずの文字列が新フォントでは収まらない」状態になり、描画時の `DT_END_ELLIPSIS` が
//! 末尾——#1470 / #1554 が残すと決めた拡張子——を食う。
//!
//! そこで両方をこの型に閉じ、[`LabelLayout::for_font`] を**唯一の作り方**にした。行高を得る
//! 道が構築しかないので、フォントを差し替えるとキャッシュが空から始まることがコンパイラ側で
//! 決まる（`ViewState` は行高を読むために `LabelLayout` を持たざるを得ない）。
//!
//! # なぜキャッシュするのか（#1625 の実測）
//!
//! 一覧本文のフォント `Segoe UI Variable Text` は日本語グリフを持たず、GDI のフォントリンク
//! （→ `Yu Gothic UI`）を通る。1 回の幅計測が ASCII の 6.1µs に対し日本語で 85.7µs（96 DPI・
//! 実測）で、中間省略の二分探索は 1 つの名前につき 7 回前後呼ぶ。枠に収まらない日本語名 1 件が
//! 324µs（96 DPI）/ 390µs（144 DPI）で、`WM_PAINT` 1 回のラベルコストの 6 割を占めていた。
//! 可視セルは 96 DPI・中サイズで数百に達するため、同じ (幅, 名前) を毎フレーム測り直す形では
//! スクロールもホバーも引っかかる。
//!
//! キャッシュは**結果を変えない**（同じフォント・同じ幅・同じ名前なら測り直しても同じ値）。
//! 表示が変わったらキャッシュのバグである。

use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Graphics::Gdi::{GetDC, HFONT, HGDIOBJ, ReleaseDC, SelectObject};

/// 中間省略キャッシュの保持上限（幅をまたいだ合計エントリ数）。
///
/// 超過したら丸ごと捨てる（LRU は持たない）。可視セル数を十分に上回る値なら、捨てた直後に
/// 詰め直すのは高々 1 フレームぶんで、同じ画面を測り直し続ける事態にはならない——96 DPI・
/// 中サイズ（セル 120×133）で 4K 全画面に並ぶのは 32 列 × 16 行 = 512 セル、詳細一覧の名前列は
/// 行高 20px で 108 行。最も広い場合の 4 倍を確保しておく。
const FIT_CACHE_CAPACITY: usize = 2048;

/// フォント 1 世代ぶんの行高と中間省略キャッシュ。
pub(super) struct LabelLayout {
    /// [`crate::presentation::text_draw::line_height`] の実測値（実 px・#1624）。
    line_height: i32,
    /// 描画は `&ViewState` で走る（`renderer::paint`）ため内部可変性で通す。UI スレッド単独から
    /// しか触らないので `RefCell` で足りる。
    fit: RefCell<FitCache>,
}

impl LabelLayout {
    /// `font` を実測して 1 世代を作る。**行高を得る唯一の入口**。
    ///
    /// フォントを差し替える側（生成・テーマ適用・DPI 変更）はこれを呼び直すしかないので、
    /// 省略結果のキャッシュが旧フォントのまま残ることが起こらない。
    pub(super) fn for_font(font: HFONT) -> Self {
        Self {
            line_height: measure_line_height(font),
            fit: RefCell::new(FitCache::default()),
        }
    }

    /// フォント 1 行の高さ（実 px）。グリッドのラベル枠・セル高・インラインリネームの `EDIT` 高が
    /// ここから導かれる（#1624）。
    pub(super) fn line_height(&self) -> i32 {
        self.line_height
    }

    /// 幅 `width` へ詰めた `name` を返す。未登録なら `compute` で計算して覚える。
    ///
    /// `None` は「中間省略を使わない」＝呼び出し側は元の名前をそのまま `DT_END_ELLIPSIS` で描け、
    /// という意味で、**`compute` が返した `None` もそのまま覚える**（収まる名前を毎フレーム測り
    /// 直さないため。`Option<&Option<String>>` の外側が未登録、内側が「詰めない」）。
    ///
    /// 戻り値は複製する。借用を返すと `RefCell` の借用が描画中ずっと生き、`compute` の中から
    /// 再入したときに破綻する。20 文字前後の `String` の複製は、避けたい幅計測（日本語 85.7µs）
    /// と比べて無視できる。
    ///
    /// **`is_dir` はキャッシュへ触れる前に弾く**。フォルダーは拡張子を残す概念が無く常に `None`
    /// なので（#1554 の規則）、同名のファイルと同じエントリを共有させると**ファイル側が詰められ
    /// なくなる**（`report.v1.2` というフォルダーとファイルが同居すると実際に起きる）。判定を
    /// 呼び出し側に置くと、キャッシュを持たないこのモジュールのテストからは届かなくなるため、
    /// ここが唯一の門番になる（`fitted_never_mixes_a_folder_with_a_file_of_the_same_name`）。
    pub(super) fn fitted(
        &self,
        name: &str,
        width: i32,
        is_dir: bool,
        compute: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        if is_dir {
            return None;
        }
        // 借用は 2 回に分けて、`compute`（GDI を叩く）を**借用の外**で走らせる。跨いで持つと、
        // 万一そこからこのキャッシュへ戻る経路ができた時点で `RefCell` が panic する。
        if let Some(hit) = self.fit.borrow().get(name, width).cloned() {
            return hit;
        }
        let computed = compute();
        self.fit.borrow_mut().insert(name, width, computed.clone());
        computed
    }

    /// 保持エントリ数（テスト用）。
    #[cfg(test)]
    fn cached_len(&self) -> usize {
        self.fit.borrow().len
    }
}

/// `font` を画面 DC へ選んで 1 行の高さを実測する。
///
/// 取れない DC は事実上あり得ないが、0 を返すとラベル枠が潰れてセル高が壊れるため 1 へ倒す
/// （読み出し側も `max(1)` する）。
fn measure_line_height(font: HFONT) -> i32 {
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return 1;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let h = crate::presentation::text_draw::line_height(hdc);
        SelectObject(hdc, old);
        ReleaseDC(None, hdc);
        h
    }
}

/// (幅 → 名前 → 詰め結果) の 2 段マップ。
///
/// 幅を外側に置くのは、ヒット時に内側を `&str` のまま引けるため——`(i32, String)` の 1 段だと
/// 参照するだけで毎回キーの `String` を確保することになる。幅の種類は同時に数個（グリッドの段と
/// 名前列の幅）しかないので外側は小さい。
///
/// Win32 に触らないので、規則そのもの（同じキーは測り直さない・幅が違えば別物・容量で捨てる）は
/// 擬似メジャーで検査できる。
#[derive(Default)]
struct FitCache {
    by_width: HashMap<i32, HashMap<String, Option<String>>>,
    /// `by_width` の内側マップの合計要素数。容量判定のために別に数える（毎回畳み込むと
    /// 幅の数ぶん走る）。
    len: usize,
}

impl FitCache {
    fn get(&self, name: &str, width: i32) -> Option<&Option<String>> {
        self.by_width.get(&width)?.get(name)
    }

    fn insert(&mut self, name: &str, width: i32, fitted: Option<String>) {
        if self.len >= FIT_CACHE_CAPACITY {
            self.by_width.clear();
            self.len = 0;
        }
        if self
            .by_width
            .entry(width)
            .or_default()
            .insert(name.to_string(), fitted)
            .is_none()
        {
            self.len += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::TextStyle;
    use crate::presentation::theme::typography::create_font;
    use std::cell::Cell;
    use windows::Win32::Graphics::Gdi::DeleteObject;

    /// `compute` の呼び出し回数を数える `LabelLayout`。行高は使わないので DC を触らずに組む。
    fn empty_layout() -> LabelLayout {
        LabelLayout {
            line_height: 19,
            fit: RefCell::new(FitCache::default()),
        }
    }

    #[test]
    fn a_second_lookup_of_the_same_key_does_not_compute_again() {
        // ここが崩れると #1625 は何も直さない（日本語 1 件 324µs の二分探索が毎フレーム走る）。
        let layout = empty_layout();
        let calls = Cell::new(0);
        let compute = || {
            calls.set(calls.get() + 1);
            Some("とても長い日….txt".to_string())
        };
        let first = layout.fitted("とても長い日本語のファイル名です.txt", 112, false, compute);
        assert_eq!(calls.get(), 1);
        let second = layout.fitted(
            "とても長い日本語のファイル名です.txt",
            112,
            false,
            || panic!("2 回目に計算が走った"),
        );
        assert_eq!(first, second);
        assert_eq!(calls.get(), 1, "計算が 2 回走っている");
    }

    #[test]
    fn a_name_that_fits_is_remembered_too() {
        // `None`（詰めない）も覚える。ここを「未登録」と区別できないと、収まる名前——一覧の
        // 大多数——を毎フレーム測り直すことになる（日本語の短い名前でも 20.8µs/件）。
        let layout = empty_layout();
        assert_eq!(layout.fitted("報告書.txt", 112, false, || None), None);
        assert_eq!(
            layout.fitted("報告書.txt", 112, false, || panic!(
                "2 回目に計算が走った"
            )),
            None
        );
    }

    #[test]
    fn a_different_width_is_a_different_entry() {
        // 幅をキーから落とすと、狭い枠で詰めた文字列を広い枠へ（逆も）使い回して表示が壊れる。
        // グリッドの 3 段（112 / 160 / 208）と名前列が同じキャッシュを共有する。
        let layout = empty_layout();
        assert_eq!(
            layout.fitted("a-long-document-name.docx", 112, false, || Some(
                "a-long….docx".to_string()
            )),
            Some("a-long….docx".to_string())
        );
        assert_eq!(
            layout.fitted("a-long-document-name.docx", 208, false, || Some(
                "a-long-document….docx".to_string()
            )),
            Some("a-long-document….docx".to_string()),
            "幅 112 の結果が幅 208 へ漏れている"
        );
    }

    #[test]
    fn fitted_never_mixes_a_folder_with_a_file_of_the_same_name() {
        // フォルダーは常に `None`（#1554 は拡張子を残す概念が無いので詰めない）。それを
        // キャッシュへ載せると、同名のファイルが「詰めない」として引かれて詰まらなくなる。
        // `report.v1.2` という名前はフォルダーとファイルの両方で実在し得る。
        let layout = empty_layout();
        // フォルダーはキャッシュへ触らせない＝エントリが増えない。
        assert_eq!(
            layout.fitted("report.v1.2", 112, true, || panic!(
                "フォルダーで計算が走った"
            )),
            None
        );
        assert_eq!(layout.cached_len(), 0, "フォルダーがキャッシュへ載っている");
        // 同名のファイルは、フォルダーの `None` に邪魔されず詰まる。
        assert_eq!(
            layout.fitted("report.v1.2", 112, false, || Some("rep….v1.2".to_string())),
            Some("rep….v1.2".to_string()),
            "フォルダーの結果がファイルへ漏れている"
        );
    }

    #[test]
    fn going_over_capacity_clears_but_never_changes_the_result() {
        // 容量で捨てるのは省略の**速さ**の話で、返る値は捨てる前後で同じでなければならない。
        // 捨てたあとに古い値を返す実装だと、ここで詰め結果が食い違う。
        let layout = empty_layout();
        for i in 0..(FIT_CACHE_CAPACITY + 16) {
            let name = format!("name-{i}.txt");
            let want = Some(format!("n{i}….txt"));
            let got = layout.fitted(&name, 112, false, || want.clone());
            assert_eq!(got, want, "{name} の詰め結果が変わった");
        }
        assert!(
            layout.cached_len() <= FIT_CACHE_CAPACITY,
            "容量 {FIT_CACHE_CAPACITY} を超えて保持している: {}",
            layout.cached_len()
        );
        // 捨てた直後も、計算し直せば同じ値が返る（キャッシュは結果を変えない）。
        let again = layout.fitted("name-0.txt", 112, false, || Some("n0….txt".to_string()));
        assert_eq!(again, Some("n0….txt".to_string()));
    }

    /// 実フォントで `for_font` を通した 1 世代は、行高が実測値で、キャッシュが空から始まる。
    #[test]
    fn a_new_generation_starts_with_an_empty_cache() {
        unsafe {
            let font = create_font(TextStyle::Body, 96, None, None);
            let layout = LabelLayout::for_font(font);
            assert!(layout.line_height() > 0, "行高が測れていない");
            assert_eq!(layout.cached_len(), 0, "作った直後にエントリがある");
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
    }

    /// フォントを差し替えると、同じ名前・同じ幅でも**新しいフォントの実測で**詰め直される（#1625）。
    ///
    /// 旧実装（裸の `i32` の行高 ＋ 別フィールドのキャッシュ）で無効化を忘れると、詰めたはずの
    /// 文字列が新フォントでは幅を超え、描画時の `DT_END_ELLIPSIS` が拡張子を食う。ここでは
    /// **サイズ違いの 2 つの実フォントで詰め結果が実際に変わる**ことを先に確かめ（これが無いと
    /// 「どちらも同じ結果」で緑になり検査が何も守らない）、世代ごとの `LabelLayout` が
    /// それぞれの値を返すことを対にする。
    #[test]
    fn swapping_the_font_refits_from_scratch() {
        const NAME: &str = "とても長い日本語のファイル名です2026年度.txt";
        const WIDTH: i32 = 112;

        /// `font` で `NAME` を幅 `WIDTH` へ詰めた結果。
        fn fit_with(font: HFONT) -> Option<String> {
            unsafe {
                let hdc = windows::Win32::Graphics::Gdi::CreateCompatibleDC(None);
                let old = SelectObject(hdc, HGDIOBJ(font.0));
                let out =
                    crate::presentation::text_ellipsis::fit_with_extension(NAME, WIDTH, |s| {
                        crate::presentation::text_draw::measure_width(hdc, s)
                    });
                SelectObject(hdc, old);
                let _ = windows::Win32::Graphics::Gdi::DeleteDC(hdc);
                out
            }
        }

        unsafe {
            let small = create_font(TextStyle::Body, 96, None, Some(8));
            let large = create_font(TextStyle::Body, 96, None, Some(16));
            let small_fit = fit_with(small);
            let large_fit = fit_with(large);
            // 対照: この 2 フォントでは詰め結果が実際に違う（＝世代を混ぜると見た目が壊れる）。
            assert_ne!(
                small_fit, large_fit,
                "2 フォントで詰め結果が同じ＝対照になっていない"
            );

            // 小さいフォントの世代で覚えさせる。
            let gen_small = LabelLayout::for_font(small);
            assert_eq!(
                gen_small.fitted(NAME, WIDTH, false, || fit_with(small)),
                small_fit.clone()
            );
            // フォントを差し替える＝新しい世代を作る。行高を得る道が構築しかないので、
            // 差し替え側はこれを通るしかない。
            let gen_large = LabelLayout::for_font(large);
            assert_eq!(gen_large.cached_len(), 0, "新世代が空から始まっていない");
            assert_eq!(
                gen_large.fitted(NAME, WIDTH, false, || fit_with(large)),
                large_fit,
                "旧世代の詰め結果が残っている"
            );
            assert_ne!(
                gen_small.line_height(),
                gen_large.line_height(),
                "行高まで同じ＝フォントが差し替わっていない"
            );

            let _ = DeleteObject(HGDIOBJ(small.0));
            let _ = DeleteObject(HGDIOBJ(large.0));
        }
    }
}
