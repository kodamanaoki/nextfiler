//! 画像プレビューの向き（回転と反転、#1488）。
//!
//! Win32 に触れない純粋な計算だけを置く。ホスト（[`super`]）は向きが変わったときにだけ
//! [`Orientation::transform_pbgra`] で並べ替えた DIB を 1 枚作り、以降の `WM_PAINT` は
//! その DIB を今までどおり `AlphaBlend` するだけになる。
//!
//! ## なぜ「描くときに回す」ではなく「1 枚作り直す」なのか
//!
//! 描画は `AlphaBlend`（`AC_SRC_ALPHA`）の 1 呼び出しで、透過 PNG をホストの地へ正しく重ねる
//! ことがこの API を選んでいる理由である。ところが `AlphaBlend` は**負の幅（＝反転）も回転も
//! 受け付けない**——`StretchBlt` の負の幅も `SetWorldTransform` も効かない。回した絵を出す道は
//! 「元のピクセルを並べ替えた DIB をもう 1 枚持つ」しかなく、それは向きを変えた瞬間にだけ
//! 走る操作なので、毎フレームの費用にはならない。
//!
//! 並べ替えた DIB は幅と高さが**実際に入れ替わっている**ので、[`super::image_view::ImageView`]
//! （倍率・パン・フィット・クランプ）は 1 行も変えずにそのまま正しく動く。向きを知っている
//! 必要があるのはこのモジュールと、DIB を作り直すところだけになる。
//!
//! ## 状態は「四半回転の回数」と「鏡像かどうか」の 2 つ
//!
//! 回転 4 通り × 反転の有無で 8 通り、これは正方形の対称性（二面体群 D4）そのものである。
//! 「左右反転フラグ」と「上下反転フラグ」を別々に持つと、90 度回した後の左右反転が上下反転に
//! なる（回転と鏡像が可換でない）ことを表せず、操作の順番で結果が食い違う。ここでは
//!
//! > **元画像へ、まず鏡像（[`Orientation::mirrored`] のとき）を適用し、
//! > 次に時計回りへ [`Orientation::turns`] 回だけ四半回転する**
//!
//! という 1 つの規約に畳んである。利用者の操作（右回転・左回転・左右反転・上下反転）は
//! すべて「今の向きの**出力**へさらに変換を掛ける」ものなので、この表現へ落とすときに
//! 反交換関係（`H ∘ R = R⁻¹ ∘ H`）が効く。各メソッドの式はそこから導いた。

/// 画像プレビューの向き。[`Orientation::IDENTITY`] が元のままを表す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Orientation {
    /// 時計回りの四半回転の回数（0〜3）。**鏡像を適用した後に**掛ける。
    turns: u8,
    /// 左右の鏡像。**回転より先に**適用する。
    mirrored: bool,
}

impl Orientation {
    /// 元画像のままの向き。
    pub const IDENTITY: Self = Self {
        turns: 0,
        mirrored: false,
    };

    /// 元画像のままか（＝並べ替えた DIB を作る必要が無いか）。
    pub fn is_identity(self) -> bool {
        self == Self::IDENTITY
    }

    /// 表示中の絵を時計回りへ 90 度回す。
    pub fn rotate_cw(self) -> Self {
        Self {
            turns: (self.turns + 1) % 4,
            ..self
        }
    }

    /// 表示中の絵を反時計回りへ 90 度回す。
    pub fn rotate_ccw(self) -> Self {
        Self {
            turns: (self.turns + 3) % 4,
            ..self
        }
    }

    /// 表示中の絵を左右反転する。
    ///
    /// 出力へ水平鏡像 `H` を掛けるので `H ∘ Rᵗ ∘ Mᵐ` になる。`H ∘ Rᵗ = R⁻ᵗ ∘ H` で `H` を
    /// 右へ送ると `R⁻ᵗ ∘ Mᵐ⁺¹`——**回転の向きが裏返り、鏡像が反転する**。
    pub fn flip_horizontal(self) -> Self {
        Self {
            turns: (4 - self.turns) % 4,
            mirrored: !self.mirrored,
        }
    }

    /// 表示中の絵を上下反転する。
    ///
    /// 垂直鏡像は `V = R² ∘ H` なので、[`Self::flip_horizontal`] の式へさらに半回転が乗る。
    pub fn flip_vertical(self) -> Self {
        Self {
            turns: (6 - self.turns) % 4,
            mirrored: !self.mirrored,
        }
    }

    /// この向きで出力される寸法。四半回転が奇数回なら幅と高さが入れ替わる。
    pub fn output_size(self, width: i32, height: i32) -> (i32, i32) {
        if self.turns % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// 32bpp のピクセル列（トップダウン・行の詰め物なし）をこの向きへ並べ替える。
    ///
    /// 画素の値には触れないので、呼び出し側が渡すのが PBGRA なら戻り値も PBGRA のまま
    /// （`AlphaBlend` にそのまま渡せる）。戻り値の長さは常に `width * height` で、
    /// 並びは [`Self::output_size`] の寸法に対するトップダウンになる。
    ///
    /// `src` が `width * height` に満たないときは空を返す（呼び出し側で扱えない DIB を
    /// 掴んだときに、ここで境界外を読まないための門）。
    pub fn transform_pbgra(self, src: &[u32], width: i32, height: i32) -> Vec<u32> {
        let (w, h) = (width.max(0) as usize, height.max(0) as usize);
        if w == 0 || h == 0 || src.len() < w * h {
            return Vec::new();
        }
        let (ow, _oh) = self.output_size(width, height);
        let ow = ow as usize;
        let mut dst = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                // 鏡像は回転より先。ここで x を折り返してから、下の式へ入れる。
                let mx = if self.mirrored { w - 1 - x } else { x };
                // 四半回転を回数ぶん畳んだ閉じた式（1 回ずつ回すループと同じ結果）。
                // 奇数回では出力の幅が h になるので、`ow` を使って添字を組む。
                let (dx, dy) = match self.turns {
                    0 => (mx, y),
                    1 => (h - 1 - y, mx),
                    2 => (w - 1 - mx, h - 1 - y),
                    _ => (y, w - 1 - mx),
                };
                dst[dy * ow + dx] = src[y * w + x];
            }
        }
        dst
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2×3（幅 2・高さ 3）の既知パターン。値そのものが「元の位置」を表す。
    ///
    /// ```text
    /// 0 1
    /// 2 3
    /// 4 5
    /// ```
    const W: i32 = 2;
    const H: i32 = 3;
    fn src() -> Vec<u32> {
        (0..6).collect()
    }

    /// 見やすさのため、変換結果を行ごとの `Vec` にして返す。
    fn rows(o: Orientation) -> Vec<Vec<u32>> {
        let out = o.transform_pbgra(&src(), W, H);
        let (ow, oh) = o.output_size(W, H);
        (0..oh as usize)
            .map(|y| out[y * ow as usize..(y + 1) * ow as usize].to_vec())
            .collect()
    }

    #[test]
    fn four_right_turns_return_to_the_original() {
        let mut o = Orientation::IDENTITY;
        for _ in 0..4 {
            o = o.rotate_cw();
        }
        assert_eq!(o, Orientation::IDENTITY);
        assert!(o.is_identity());
    }

    #[test]
    fn rotate_cw_and_ccw_are_inverses() {
        // 8 通りすべてから往復して戻ることを見る（片方向だけ実装がずれていると落ちる）。
        for o in all_orientations() {
            assert_eq!(o.rotate_cw().rotate_ccw(), o, "{o:?}");
            assert_eq!(o.rotate_ccw().rotate_cw(), o, "{o:?}");
        }
    }

    #[test]
    fn flipping_twice_is_identity() {
        for o in all_orientations() {
            assert_eq!(o.flip_horizontal().flip_horizontal(), o, "{o:?}");
            assert_eq!(o.flip_vertical().flip_vertical(), o, "{o:?}");
        }
    }

    /// **回転と反転は可換でない。** 「左右反転フラグ」と「上下反転フラグ」を回転と独立に持つ
    /// 実装はこの 2 つを同じ向きにしてしまう（90 度回した後の左右反転は、回す前の左右反転とは
    /// 別物で、見た目には上下反転になる）。
    #[test]
    fn a_flip_after_a_quarter_turn_is_not_the_same_as_before_it() {
        let after = Orientation::IDENTITY.rotate_cw().flip_horizontal();
        let before = Orientation::IDENTITY.flip_horizontal().rotate_cw();
        assert_ne!(after, before);
        // 実際の見え方でも別物であることを画素で押さえる（表現だけの違いではない）。
        assert_ne!(rows(after), rows(before));
    }

    /// 上下反転は「半回転 ＋ 左右反転」と同じ。式の導出（`V = R² ∘ H`）を固定する。
    #[test]
    fn a_vertical_flip_is_a_half_turn_plus_a_horizontal_flip() {
        for o in all_orientations() {
            assert_eq!(
                o.flip_vertical(),
                o.flip_horizontal().rotate_cw().rotate_cw(),
                "{o:?}"
            );
        }
    }

    #[test]
    fn odd_quarter_turns_swap_the_output_size() {
        let o = Orientation::IDENTITY;
        assert_eq!(o.output_size(W, H), (2, 3));
        assert_eq!(o.rotate_cw().output_size(W, H), (3, 2));
        assert_eq!(o.rotate_cw().rotate_cw().output_size(W, H), (2, 3));
        assert_eq!(o.rotate_ccw().output_size(W, H), (3, 2));
        // 鏡像だけでは入れ替わらない。
        assert_eq!(o.flip_horizontal().output_size(W, H), (2, 3));
    }

    /// 8 通りすべての行き先を既知パターンで固定する。
    ///
    /// **転置と鏡像の取り違え**——「時計回り 90 度」のつもりが左右反転になっている、という
    /// この種の実装で最も出やすい間違いは、ここでしか捕まらない（群の法則はどちらでも成り立つ）。
    #[test]
    fn transform_pbgra_moves_the_corner_pixel_to_the_expected_corner() {
        let id = Orientation::IDENTITY;
        assert_eq!(rows(id), vec![vec![0, 1], vec![2, 3], vec![4, 5]]);
        // 時計回り 90 度: 左下（4）が左上へ来る。
        assert_eq!(rows(id.rotate_cw()), vec![vec![4, 2, 0], vec![5, 3, 1]]);
        // 180 度。
        assert_eq!(
            rows(id.rotate_cw().rotate_cw()),
            vec![vec![5, 4], vec![3, 2], vec![1, 0]]
        );
        // 反時計回り 90 度: 右上（1）が左上へ来る。
        assert_eq!(rows(id.rotate_ccw()), vec![vec![1, 3, 5], vec![0, 2, 4]]);
        // 左右反転。
        assert_eq!(
            rows(id.flip_horizontal()),
            vec![vec![1, 0], vec![3, 2], vec![5, 4]]
        );
        // 上下反転。
        assert_eq!(
            rows(id.flip_vertical()),
            vec![vec![4, 5], vec![2, 3], vec![0, 1]]
        );
        // 左右反転してから時計回り 90 度（＝転置）。
        assert_eq!(
            rows(id.flip_horizontal().rotate_cw()),
            vec![vec![5, 3, 1], vec![4, 2, 0]]
        );
        // 左右反転してから反時計回り 90 度。
        assert_eq!(
            rows(id.flip_horizontal().rotate_ccw()),
            vec![vec![0, 2, 4], vec![1, 3, 5]]
        );
    }

    /// 並べ替えなので、出てくる画素の多重集合は必ず元と一致する（落とさない・重複させない）。
    #[test]
    fn transform_pbgra_preserves_every_pixel_value() {
        for o in all_orientations() {
            let mut out = o.transform_pbgra(&src(), W, H);
            out.sort_unstable();
            assert_eq!(out, src(), "{o:?}");
        }
    }

    #[test]
    fn a_single_pixel_image_survives_every_orientation() {
        for o in all_orientations() {
            assert_eq!(o.transform_pbgra(&[0xDEAD_BEEF], 1, 1), vec![0xDEAD_BEEF]);
            assert_eq!(o.output_size(1, 1), (1, 1));
        }
    }

    /// 寸法と実データが食い違う DIB を掴んだときに、境界外を読まずに空で返す。
    #[test]
    fn a_short_or_degenerate_source_yields_nothing() {
        let o = Orientation::IDENTITY.rotate_cw();
        assert!(
            o.transform_pbgra(&[0, 1], W, H).is_empty(),
            "画素が足りない"
        );
        assert!(o.transform_pbgra(&src(), 0, 3).is_empty());
        assert!(o.transform_pbgra(&src(), 2, 0).is_empty());
        assert!(o.transform_pbgra(&src(), -1, 3).is_empty());
    }

    /// 8 通りの向きを、操作の合成だけで（内部表現を直に組まずに）並べる。
    fn all_orientations() -> Vec<Orientation> {
        let mut v = Vec::new();
        for mirrored in [false, true] {
            let base = if mirrored {
                Orientation::IDENTITY.flip_horizontal()
            } else {
                Orientation::IDENTITY
            };
            let mut o = base;
            for _ in 0..4 {
                v.push(o);
                o = o.rotate_cw();
            }
        }
        assert_eq!(v.len(), 8);
        // 8 つが互いに異なる（＝表現が潰れていない）。
        for i in 0..v.len() {
            for j in (i + 1)..v.len() {
                assert_ne!(v[i], v[j], "{i} と {j} が同じ向きになっている");
            }
        }
        v
    }
}
