//! マウスジェスチャ（#1436）の純粋ロジック。
//!
//! 右ボタン押下中のポインター移動を方向列（上下左右）へ変換し、その列（[`Gesture`]）に
//! コマンドを割り当てる。本モジュールは Win32 に触れない——実際の右ボタン押下・移動の監視は
//! `item_list_view` が担い、ここは「移動列から方向列を作る」（[`GestureTracker`]）ことと
//! 「方向列の文字列表現を解釈する」（[`Gesture::parse`]）ことだけを持つ。
//!
//! 既定の割当（[`DEFAULT_GESTURE_BINDINGS`]）と既定の判定距離（[`DEFAULT_STROKE_PX_96DPI`]）は
//! ここに置き、設定側の解決（`config.toml` の `[mouse_gestures]` を重ねる）は presentation 層の
//! `keyboard::binding::merge` が担う。

use std::fmt;

/// ジェスチャの向き。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    /// `U`/`D`/`L`/`R`（大文字小文字は呼び出し側が揃える）から向きを引く。
    fn from_char(c: char) -> Option<Self> {
        match c {
            'U' => Some(Self::Up),
            'D' => Some(Self::Down),
            'L' => Some(Self::Left),
            'R' => Some(Self::Right),
            _ => None,
        }
    }

    /// `to_notation` で使う 1 文字表記。
    fn to_char(self) -> char {
        match self {
            Self::Up => 'U',
            Self::Down => 'D',
            Self::Left => 'L',
            Self::Right => 'R',
        }
    }

    /// 表示用の矢印 1 文字。
    fn arrow(self) -> char {
        match self {
            Self::Up => '↑',
            Self::Down => '↓',
            Self::Left => '←',
            Self::Right => '→',
        }
    }
}

/// マウスジェスチャの方向列（例: 左→右）。
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Gesture(Vec<Direction>);

impl Gesture {
    /// `"LR"` のような表記を解釈する。前後の空白は無視し、大文字小文字も無視する。
    ///
    /// 次はエラー: 空文字列、`U`/`D`/`L`/`R` 以外の文字、**同じ向きの連続**（`"LL"`）。
    /// 連続は認識器（[`GestureTracker`]）が絶対に生成しない形なので、設定ファイルの手打ちの
    /// 誤りとみなして拒む。
    pub fn parse(s: &str) -> Result<Gesture, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("空のジェスチャは指定できません".to_string());
        }
        let mut dirs = Vec::with_capacity(trimmed.len());
        for c in trimmed.chars() {
            let upper = c.to_ascii_uppercase();
            let dir = Direction::from_char(upper)
                .ok_or_else(|| format!("'{c}' は U/D/L/R のいずれでもありません"))?;
            if dirs.last() == Some(&dir) {
                return Err(format!(
                    "同じ向き '{upper}' が連続しています（認識器はこの形を生成しません）"
                ));
            }
            dirs.push(dir);
        }
        Ok(Gesture(dirs))
    }

    /// 方向列を持たないか（生成直後の空ジェスチャ）。
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 方向列そのもの。
    pub fn directions(&self) -> &[Direction] {
        &self.0
    }

    /// 末尾へ 1 方向を積む。
    pub fn push(&mut self, dir: Direction) {
        self.0.push(dir);
    }

    /// `config.toml` のキーに使う `"LR"` 形式。[`parse`](Self::parse) の逆。
    pub fn to_notation(&self) -> String {
        self.0.iter().map(|d| d.to_char()).collect()
    }
}

impl fmt::Display for Gesture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let arrows: Vec<String> = self.0.iter().map(|d| d.arrow().to_string()).collect();
        write!(f, "{}", arrows.join(" "))
    }
}

/// 右ボタン押下中のポインター移動から方向列を組み立てる。
///
/// 画面座標系（`y` は下向き）を前提にする。`dx`/`dy` の絶対値が大きい方の軸を採用し
/// （同値なら水平を優先）、その値が `stroke`（px）以上になった時点で 1 方向を確定する。
pub struct GestureTracker {
    anchor: (i32, i32),
    dirs: Gesture,
    stroke: i32,
}

impl GestureTracker {
    /// `start` を起点に追跡を始める。`stroke` は 1 未満なら 1 に丸める。
    pub fn new(start: (i32, i32), stroke: i32) -> Self {
        Self {
            anchor: start,
            dirs: Gesture(Vec::new()),
            stroke: stroke.max(1),
        }
    }

    /// ポインターが `pt` へ移動したことを伝える。方向を 1 つ確定したら `true` を返す。
    ///
    /// 直前と同じ方向へさらに動いただけのときは積まずに `anchor` だけ更新する（同方向の
    /// 連続は起きない設計）。閾値未満の移動は無視し、`anchor` も動かさない。
    pub fn feed(&mut self, pt: (i32, i32)) -> bool {
        let dx = pt.0 - self.anchor.0;
        let dy = pt.1 - self.anchor.1;
        let (adx, ady) = (dx.abs(), dy.abs());
        let dominant_is_horizontal = adx >= ady;
        let magnitude = if dominant_is_horizontal { adx } else { ady };
        if magnitude < self.stroke {
            return false;
        }

        let dir = if dominant_is_horizontal {
            if dx >= 0 {
                Direction::Right
            } else {
                Direction::Left
            }
        } else if dy < 0 {
            Direction::Up
        } else {
            Direction::Down
        };

        if self.dirs.0.last() == Some(&dir) {
            // 同方向の続き: 積まずに anchor だけ進める。
            self.anchor = pt;
            return false;
        }

        self.dirs.push(dir);
        self.anchor = pt;
        true
    }

    /// これまでに確定したジェスチャ。
    pub fn gesture(&self) -> &Gesture {
        &self.dirs
    }

    /// 1 方向でも確定しているか。
    pub fn has_stroke(&self) -> bool {
        !self.dirs.is_empty()
    }
}

/// 既定のジェスチャ割当（`(ジェスチャ表記, コマンド名)`）。
pub const DEFAULT_GESTURE_BINDINGS: &[(&str, &str)] =
    &[("L", "go-back"), ("R", "go-forward"), ("U", "go-up")];

/// 96DPI での既定の判定距離（px）。
pub const DEFAULT_STROKE_PX_96DPI: i32 = 24;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_case_and_whitespace() {
        let g = Gesture::parse(" lr ").unwrap();
        assert_eq!(g.directions(), &[Direction::Left, Direction::Right]);
    }

    #[test]
    fn parse_rejects_empty_invalid_and_repeats() {
        assert!(Gesture::parse("").is_err());
        assert!(Gesture::parse("LX").is_err());
        assert!(Gesture::parse("LL").is_err());
    }

    #[test]
    fn display_uses_arrows() {
        let g = Gesture::parse("LU").unwrap();
        assert_eq!(g.to_string(), "← ↑");
    }

    #[test]
    fn tracker_ignores_movement_below_stroke() {
        let mut t = GestureTracker::new((0, 0), 24);
        assert!(!t.feed((10, 0)));
        assert!(!t.has_stroke());
    }

    #[test]
    fn tracker_picks_dominant_axis() {
        let mut t = GestureTracker::new((0, 0), 24);
        assert!(t.feed((30, 10)));
        assert_eq!(t.gesture().directions(), &[Direction::Right]);

        let mut t = GestureTracker::new((0, 0), 24);
        assert!(t.feed((5, -40)));
        assert_eq!(t.gesture().directions(), &[Direction::Up]);
    }

    #[test]
    fn tracker_does_not_repeat_same_direction() {
        // 「右へ 3 画ぶん」動いても最初の 1 回だけ確定し、以降は同方向の続きとして
        // 積まれない（anchor だけ進む）。
        let mut t = GestureTracker::new((0, 0), 24);
        assert!(t.feed((30, 0)));
        assert!(!t.feed((60, 0)));
        assert!(!t.feed((90, 0)));
        assert_eq!(t.gesture().directions(), &[Direction::Right]);
    }

    #[test]
    fn tracker_records_back_and_forth() {
        let mut t = GestureTracker::new((0, 0), 24);
        assert!(t.feed((30, 0)));
        assert!(t.feed((0, 0)));
        assert_eq!(
            t.gesture().directions(),
            &[Direction::Right, Direction::Left]
        );
    }
}
