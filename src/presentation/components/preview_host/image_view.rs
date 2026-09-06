//! 画像プレビューのズームとパン（#1362）。
//!
//! Win32 に触れない純粋な計算だけを置く。ホスト（[`super`]）は毎回の `WM_PAINT` で
//! [`ImageView::dest_rect`] を呼び、返った矩形へ `AlphaBlend` するだけになる。
//!
//! ## 状態は「倍率」と「画像左上の描画位置」の 2 つ
//!
//! パンを「表示中心の画像座標」で持つと、枠の大きさが変わるたびに中心の意味が変わり、
//! クランプと往復して丸め誤差が溜まる。ここでは**内容矩形の左上を原点とした画像左上の位置**
//! （[`ImageView::offset`]）で持つ。これならクランプが「両端が枠の内側へ入らない」という
//! 1 つの不等式で書けて、拡大縮小の不動点も差の一次式で解ける。
//!
//! 倍率は [`ImageView::scale`] が `None` のあいだ**フィット**を意味する。フィット倍率は枠の
//! 大きさに依るため値として持たず、必要になったところで [`fit_scale`] から求める。こうすると
//! ペイン幅をドラッグで変えている間もフィット表示が枠へ追随する。

/// 縮小の下限（25%）。
pub const MIN_SCALE: f64 = 0.25;
/// 拡大の上限（800%）。
pub const MAX_SCALE: f64 = 8.0;
/// ホイール 1 ノッチぶんの倍率。
pub const ZOOM_STEP: f64 = 1.25;

/// 枠（内容矩形）に画像を内接させる倍率。
///
/// 画像が枠より小さいときも枠いっぱいまで**拡大する**。これは #795 からの既存の挙動で、
/// ここで縮小専用（`.min(1.0)`）に変えると小さい画像の見え方が変わってしまう。
pub fn fit_scale(view: (i32, i32), image: (i32, i32)) -> f64 {
    let (vw, vh) = (view.0.max(1) as f64, view.1.max(1) as f64);
    let (iw, ih) = (image.0.max(1) as f64, image.1.max(1) as f64);
    (vw / iw).min(vh / ih)
}

/// 画像プレビューの表示状態。内容が差し替わるたびに [`ImageView::reset`] でフィットへ戻す。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageView {
    /// 等倍を 1.0 とする表示倍率。`None` はフィット（枠から毎回算出する）。
    scale: Option<f64>,
    /// 内容矩形の左上を原点とした、画像左上の描画位置（px）。`scale` が `None` の間は使わない。
    offset: (f64, f64),
}

impl Default for ImageView {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageView {
    /// フィット表示の初期状態。
    pub const fn new() -> Self {
        Self {
            scale: None,
            offset: (0.0, 0.0),
        }
    }

    /// フィット表示へ戻す。内容の差し替え（`set_content`）ごとに呼ぶ。
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// フィット表示中か。
    pub fn is_fit(&self) -> bool {
        self.scale.is_none()
    }

    /// いま実際に使われている倍率。
    pub fn effective_scale(&self, view: (i32, i32), image: (i32, i32)) -> f64 {
        self.scale.unwrap_or_else(|| fit_scale(view, image))
    }

    /// 画像を描く矩形 `(x, y, w, h)`。座標は内容矩形の左上を原点とする。
    ///
    /// フィット中は枠の中央へ置く。倍率を持っているときは [`Self::offset`] をそのまま使う
    /// （オフセットは変更のたびにクランプ済みなので、ここでは丸めるだけ）。
    pub fn dest_rect(&self, view: (i32, i32), image: (i32, i32)) -> (i32, i32, i32, i32) {
        let scale = self.effective_scale(view, image);
        let (w, h) = scaled_size(image, scale);
        match self.scale {
            None => {
                let x = (view.0 - w) / 2;
                let y = (view.1 - h) / 2;
                (x, y, w, h)
            }
            Some(_) => (
                self.offset.0.round() as i32,
                self.offset.1.round() as i32,
                w,
                h,
            ),
        }
    }

    /// 画像が枠に収まりきらず、動かす余地があるか（縦横どちらかで溢れていれば真）。
    pub fn can_pan(&self, view: (i32, i32), image: (i32, i32)) -> bool {
        let (w, h) = scaled_size(image, self.effective_scale(view, image));
        w > view.0 || h > view.1
    }

    /// `cursor`（内容矩形の左上を原点とする位置）の下にある画像上の点を動かさずに倍率を掛ける。
    ///
    /// 倍率は [`MIN_SCALE`]〜[`MAX_SCALE`] に収める。上限/下限に張り付いているときに
    /// さらに同じ向きへ回しても、不動点の計算は倍率が変わらないぶん恒等変換になる。
    pub fn zoom_at(
        &mut self,
        view: (i32, i32),
        image: (i32, i32),
        cursor: (i32, i32),
        factor: f64,
    ) {
        self.materialize(view, image);
        let old = self.scale.unwrap_or(1.0);
        let new = (old * factor).clamp(MIN_SCALE, MAX_SCALE);
        // カーソル下の画像座標 `p` を固定する: offset' = cursor - p * new。
        // `p = (cursor - offset) / old` なので、割り算は 1 回で済む。
        let (cx, cy) = (cursor.0 as f64, cursor.1 as f64);
        let px = (cx - self.offset.0) / old;
        let py = (cy - self.offset.1) / old;
        self.scale = Some(new);
        self.offset = (cx - px * new, cy - py * new);
        self.clamp(view, image);
    }

    /// 等倍（100%）にする（#1488 の「等倍」コマンド）。枠の中央にある点を動かさない。
    ///
    /// [`Self::toggle_actual_size`] と違って**トグルではない**——コマンドとして呼ぶ側は
    /// 「押したら等倍」を期待するので、すでに等倍なら何も起きないのが正しい（トグルだと
    /// 2 回続けて押しただけでフィットへ落ちる）。カーソル位置を取らないのも同じ理由で、
    /// メニューやキーから呼ぶときにマウスは関係ない場所にある。
    pub fn set_actual_size(&mut self, view: (i32, i32), image: (i32, i32)) {
        let current = self.effective_scale(view, image);
        if current <= 0.0 {
            return;
        }
        let center = (view.0 / 2, view.1 / 2);
        self.zoom_at(view, image, center, 1.0 / current);
    }

    /// フィット ⇄ 等倍を切り替える（ダブルクリック）。等倍へ移るときは `cursor` の下の点を保つ。
    pub fn toggle_actual_size(&mut self, view: (i32, i32), image: (i32, i32), cursor: (i32, i32)) {
        if self.is_fit() {
            let fit = fit_scale(view, image);
            // 等倍へ移す倍率はフィット倍率に対する比。`zoom_at` の不動点の計算をそのまま使う。
            self.zoom_at(view, image, cursor, 1.0 / fit);
        } else {
            self.reset();
        }
    }

    /// 表示位置を `(dx, dy)` px ずらす（ドラッグ・ホイールのパン）。
    pub fn pan(&mut self, view: (i32, i32), image: (i32, i32), delta: (i32, i32)) {
        self.materialize(view, image);
        self.offset.0 += delta.0 as f64;
        self.offset.1 += delta.1 as f64;
        self.clamp(view, image);
    }

    /// フィット中なら、いまの見え方をそのまま倍率とオフセットへ写し取る。
    ///
    /// ズームもパンも「今そこに見えている絵」からの相対操作なので、どちらの入口もまずここを
    /// 通す。写し取る値が [`Self::dest_rect`] のフィット時の分岐と一致していないと、操作した
    /// 瞬間に絵が飛ぶ。
    fn materialize(&mut self, view: (i32, i32), image: (i32, i32)) {
        if self.scale.is_some() {
            return;
        }
        let scale = fit_scale(view, image);
        let (w, h) = scaled_size(image, scale);
        self.scale = Some(scale);
        self.offset = (((view.0 - w) / 2) as f64, ((view.1 - h) / 2) as f64);
    }

    /// はみ出しの向きに応じてオフセットを詰める。
    ///
    /// - 画像が枠より**小さい**軸は中央へ固定する（端に寄ったまま止まると据わりが悪い）。
    /// - 大きい軸は、画像の端が枠の内側へ入らない範囲へ収める（＝地が覗かない）。
    fn clamp(&mut self, view: (i32, i32), image: (i32, i32)) {
        let (w, h) = scaled_size(image, self.scale.unwrap_or(1.0));
        self.offset.0 = clamp_axis(self.offset.0, view.0, w);
        self.offset.1 = clamp_axis(self.offset.1, view.1, h);
    }
}

/// 倍率を掛けた表示サイズ（最低 1px）。
fn scaled_size(image: (i32, i32), scale: f64) -> (i32, i32) {
    let w = ((image.0.max(1) as f64 * scale).round() as i32).max(1);
    let h = ((image.1.max(1) as f64 * scale).round() as i32).max(1);
    (w, h)
}

/// 1 軸ぶんのクランプ（[`ImageView::clamp`] の規則）。
fn clamp_axis(offset: f64, view: i32, content: i32) -> f64 {
    if content <= view {
        ((view - content) / 2) as f64
    } else {
        offset.clamp((view - content) as f64, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: (i32, i32) = (200, 100);
    /// 枠と同じ縦横比の画像。フィット倍率がちょうど 0.5 になる。
    const IMAGE: (i32, i32) = (400, 200);

    #[test]
    fn fit_scale_inscribes_the_image_in_the_view() {
        assert_eq!(fit_scale(VIEW, IMAGE), 0.5);
        // 縦長の画像は高さで決まる。
        assert_eq!(fit_scale((200, 100), (100, 200)), 0.5);
    }

    /// フィットは画像が枠より小さくても拡大する（#795 からの既存挙動）。
    #[test]
    fn fit_scale_also_enlarges_a_small_image() {
        assert_eq!(fit_scale((200, 100), (100, 50)), 2.0);
    }

    #[test]
    fn a_new_view_is_fit_and_centered() {
        let v = ImageView::new();
        assert!(v.is_fit());
        assert_eq!(v.dest_rect(VIEW, IMAGE), (0, 0, 200, 100));
    }

    /// 縦横比が枠と違う画像はフィットで中央へ寄る。
    #[test]
    fn fit_centers_the_image_in_the_view() {
        let v = ImageView::new();
        // 100x100 を 200x100 の枠へ → 倍率 1.0、左右に 50px ずつ余る。
        assert_eq!(v.dest_rect(VIEW, (100, 100)), (50, 0, 100, 100));
    }

    /// ズームの不動点: カーソル下の画像上の点が動かない。
    ///
    /// 左上（0,0）でズームすれば画像左上は（0,0）に留まる。ここがずれると、拡大するたびに
    /// 見ていた場所が枠の外へ逃げる。
    #[test]
    fn zooming_keeps_the_point_under_the_cursor_fixed() {
        let mut v = ImageView::new();
        v.zoom_at(VIEW, IMAGE, (0, 0), 2.0);
        assert_eq!(v.effective_scale(VIEW, IMAGE), 1.0, "0.5 の 2 倍で等倍");
        let (x, y, w, h) = v.dest_rect(VIEW, IMAGE);
        assert_eq!((x, y), (0, 0), "左上を掴んでいるので左上は動かない");
        assert_eq!((w, h), (400, 200));
    }

    /// 枠の中央でズームしたときも、その点の画像座標は変わらない。
    #[test]
    fn zooming_at_the_center_keeps_the_center_pixel() {
        let mut v = ImageView::new();
        let center = (VIEW.0 / 2, VIEW.1 / 2);
        v.zoom_at(VIEW, IMAGE, center, 2.0);
        let (x, y, w, h) = v.dest_rect(VIEW, IMAGE);
        // 中央 (100,50) の画像座標は (200,100)。等倍なら offset = 100 - 200 = -100。
        assert_eq!((x, y), (-100, -50));
        assert_eq!((w, h), (400, 200));
    }

    #[test]
    fn zoom_is_clamped_to_the_allowed_range() {
        let mut v = ImageView::new();
        for _ in 0..40 {
            v.zoom_at(VIEW, IMAGE, (0, 0), ZOOM_STEP);
        }
        assert_eq!(v.effective_scale(VIEW, IMAGE), MAX_SCALE);
        for _ in 0..80 {
            v.zoom_at(VIEW, IMAGE, (0, 0), 1.0 / ZOOM_STEP);
        }
        assert_eq!(v.effective_scale(VIEW, IMAGE), MIN_SCALE);
    }

    /// 上限に張り付いてからさらに回しても、位置は動かない（恒等変換になる）。
    #[test]
    fn zooming_past_the_limit_does_not_shift_the_image() {
        let mut v = ImageView::new();
        for _ in 0..40 {
            v.zoom_at(VIEW, IMAGE, (10, 10), ZOOM_STEP);
        }
        let before = v.dest_rect(VIEW, IMAGE);
        v.zoom_at(VIEW, IMAGE, (10, 10), ZOOM_STEP);
        assert_eq!(v.dest_rect(VIEW, IMAGE), before);
    }

    /// **`set_actual_size` はトグルではない**（#1488）。
    ///
    /// コマンドとして呼ぶ側は「押したら等倍」を期待するので、すでに等倍なら何も起きないのが
    /// 正しい。ここを [`ImageView::toggle_actual_size`] へ委ねる実装に変えると、2 回続けて
    /// 押しただけでフィットへ落ちる——このテストだけがその差を見る（id → 操作の写像を見る
    /// 側のテストは、どちらの実装でも緑になる）。
    #[test]
    fn setting_the_actual_size_twice_stays_at_actual_size() {
        let mut v = ImageView::new();
        v.set_actual_size(VIEW, IMAGE);
        assert_eq!(v.effective_scale(VIEW, IMAGE), 1.0);
        v.set_actual_size(VIEW, IMAGE);
        assert_eq!(v.effective_scale(VIEW, IMAGE), 1.0, "2 回目で落ちない");
        assert!(!v.is_fit());
    }

    /// フィットからでも拡大中からでも等倍へ着く（どちらの入口も同じ倍率になる）。
    #[test]
    fn setting_the_actual_size_lands_on_one_from_either_side() {
        // フィット（0.5 倍）から。
        let mut from_fit = ImageView::new();
        from_fit.set_actual_size(VIEW, IMAGE);
        assert_eq!(from_fit.effective_scale(VIEW, IMAGE), 1.0);

        // 拡大中（2 倍）から。
        let mut from_zoom = ImageView::new();
        from_zoom.zoom_at(VIEW, IMAGE, (0, 0), 4.0);
        assert_eq!(from_zoom.effective_scale(VIEW, IMAGE), 2.0);
        from_zoom.set_actual_size(VIEW, IMAGE);
        assert_eq!(from_zoom.effective_scale(VIEW, IMAGE), 1.0);
    }

    /// 等倍へ移るとき、枠の中央にあった画像上の点は動かない。
    ///
    /// マウスを見ないのがダブルクリックとの違いで、代わりに中央を不動点にする。ここが
    /// 左上や原点だと、メニューから等倍にした瞬間に絵が枠の外へ飛ぶ。
    #[test]
    fn setting_the_actual_size_keeps_the_center_pixel() {
        let mut v = ImageView::new();
        v.set_actual_size(VIEW, IMAGE);
        // 中央 (100,50) の画像座標はフィット（0.5 倍）で (200,100)。等倍なら
        // offset = 100 - 200 = -100 / 50 - 100 = -50。
        assert_eq!(v.dest_rect(VIEW, IMAGE), (-100, -50, 400, 200));
    }

    #[test]
    fn double_click_toggles_between_fit_and_actual_size() {
        let mut v = ImageView::new();
        v.toggle_actual_size(VIEW, IMAGE, (0, 0));
        assert!(!v.is_fit());
        assert_eq!(v.effective_scale(VIEW, IMAGE), 1.0, "等倍へ");
        v.toggle_actual_size(VIEW, IMAGE, (0, 0));
        assert!(v.is_fit(), "もう一度でフィットへ戻る");
        assert_eq!(v.dest_rect(VIEW, IMAGE), (0, 0, 200, 100));
    }

    /// 画像が枠に収まっている間はパンしても動かない（中央に固定される）。
    #[test]
    fn panning_does_nothing_while_the_image_fits() {
        let mut v = ImageView::new();
        assert!(!v.can_pan(VIEW, IMAGE));
        v.pan(VIEW, IMAGE, (50, 50));
        assert_eq!(v.dest_rect(VIEW, IMAGE), (0, 0, 200, 100));
    }

    /// 拡大して溢れたらパンできる。端を越えると地が覗くので、そこで止まる。
    #[test]
    fn panning_stops_at_the_edges_once_the_image_overflows() {
        let mut v = ImageView::new();
        v.zoom_at(VIEW, IMAGE, (0, 0), 2.0); // 400x200 が 200x100 の枠へ
        assert!(v.can_pan(VIEW, IMAGE));

        // 右へ大きく引いても、画像左端は枠の左端より内側へ入らない。
        v.pan(VIEW, IMAGE, (999, 999));
        assert_eq!(v.dest_rect(VIEW, IMAGE).0, 0);
        assert_eq!(v.dest_rect(VIEW, IMAGE).1, 0);

        // 左へ大きく引いても、画像右端は枠の右端より内側へ入らない（200 - 400 = -200）。
        v.pan(VIEW, IMAGE, (-999, -999));
        assert_eq!(v.dest_rect(VIEW, IMAGE).0, -200);
        assert_eq!(v.dest_rect(VIEW, IMAGE).1, -100);
    }

    /// 縮小して枠より小さくなった軸は、パンの履歴に関わらず中央へ戻る。
    #[test]
    fn an_axis_that_shrinks_below_the_view_is_recentered() {
        let mut v = ImageView::new();
        v.zoom_at(VIEW, IMAGE, (0, 0), 2.0);
        v.pan(VIEW, IMAGE, (-200, -100));
        v.zoom_at(VIEW, IMAGE, (0, 0), 0.25); // 等倍 → 0.25 倍（100x50）
        assert_eq!(v.dest_rect(VIEW, IMAGE), (50, 25, 100, 50));
    }

    #[test]
    fn reset_returns_to_fit() {
        let mut v = ImageView::new();
        v.zoom_at(VIEW, IMAGE, (0, 0), 4.0);
        v.reset();
        assert!(v.is_fit());
        assert_eq!(v.dest_rect(VIEW, IMAGE), (0, 0, 200, 100));
    }

    /// 枠が 0 でも倍率が発散したり 0 除算になったりしない（ペインを畳んだ瞬間に通る）。
    #[test]
    fn a_degenerate_view_or_image_does_not_blow_up() {
        let v = ImageView::new();
        let (_, _, w, h) = v.dest_rect((0, 0), (0, 0));
        assert!(w >= 1 && h >= 1);
        assert!(fit_scale((0, 0), (0, 0)).is_finite());
    }
}
