//! 「差分ツールで比較」の対象選定（#1382）。UI 型に依存しない純関数。
//!
//! # 規則（この順に評価する）
//!
//! 1. アクティブペインのマークがちょうど 2 件 → その 2 件（一覧の順）をそのまま使う。
//! 2. アクティブペインのマークが 3 件以上 → [`DiffPairError::TooManyMarked`]。
//! 3. 逆ペインが無い（1 ペイン表示）→ [`DiffPairError::NeedsTwo`]。
//! 4. 逆ペインのマークが 2 件以上 → [`DiffPairError::OtherTooManyMarked`]（どれか決められない）。
//! 5. 各ペインの 1 件 = マークがちょうど 1 件ならそれ、0 件ならカーソル項目。
//!    どちらかが得られなければ [`DiffPairError::NeedsTwo`]。
//! 6. 左右は画面上の位置（`active_is_left`）で決める。アクティブが右なら逆ペインが左。
//! 7. 最後に 2 件の種別（ファイル / フォルダー）が食い違えば [`DiffPairError::KindMismatch`]
//!    （1 の場合にも適用する）。
//!
//! Total Commander の「Compare by content」の選び方に準拠する（2 件マークならそれ、
//! 無ければ両ペインのカーソル項目）。
//!
//! **`..`（親フォルダー行）は呼び出し側で除く。** カーソルが `..` にあるときは
//! [`PaneSelection::cursor`] を `None` にして渡す。ここは `..` を知らない。

use crate::domain::file_system::FileItem;

/// 選定の入力に使える項目。
pub trait DiffCandidate {
    fn is_dir(&self) -> bool;
}

impl DiffCandidate for FileItem {
    fn is_dir(&self) -> bool {
        FileItem::is_dir(self)
    }
}

/// 1 ペイン分の選択状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSelection<T> {
    /// マーク済み項目（一覧の順）。
    pub marked: Vec<T>,
    /// カーソル項目。`..` や空の一覧では `None`（呼び出し側で除いた後の値）。
    pub cursor: Option<T>,
}

/// 比較対象を決められない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffPairError {
    /// アクティブペインのマークが 3 件以上。
    TooManyMarked,
    /// 逆ペインのマークが 2 件以上。
    OtherTooManyMarked,
    /// 2 件そろわない。
    NeedsTwo,
    /// ファイルとフォルダーの組み合わせ。
    KindMismatch,
}

/// 比較する 2 件を `(左, 右)` で返す。規則はモジュール doc。
pub fn select_pair<T: DiffCandidate + Clone>(
    active: &PaneSelection<T>,
    other: Option<&PaneSelection<T>>,
    active_is_left: bool,
) -> Result<(T, T), DiffPairError> {
    select_pair_with_origin(active, other, active_is_left)
        .map(|(left, right)| (left.item, right.item))
}

/// 選んだ 1 件と、それがどちらのペインから来たか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked<T> {
    pub item: T,
    /// アクティブペインの項目なら真、反対側のペインの項目なら偽。
    pub from_active: bool,
}

/// [`select_pair`] と同じ規則で選び、各項目の出所も返す。
///
/// 呼び出し側は項目を**出所のペインの FS** で解決する必要がある（左右の FS が違うことがある）。
/// 出所を呼び出し側で規則から再導出すると、規則を変えたときに食い違い、クラウドの項目を
/// ローカルのペインで解いてしまう。出所はここで決め、ここから返す。
pub fn select_pair_with_origin<T: DiffCandidate + Clone>(
    active: &PaneSelection<T>,
    other: Option<&PaneSelection<T>>,
    active_is_left: bool,
) -> Result<(Picked<T>, Picked<T>), DiffPairError> {
    let from_active = |item: T| Picked {
        item,
        from_active: true,
    };
    let pair = match active.marked.len() {
        2 => (
            from_active(active.marked[0].clone()),
            from_active(active.marked[1].clone()),
        ),
        0 | 1 => {
            let other = other.ok_or(DiffPairError::NeedsTwo)?;
            if other.marked.len() >= 2 {
                return Err(DiffPairError::OtherTooManyMarked);
            }
            let active_item = from_active(single(active).ok_or(DiffPairError::NeedsTwo)?);
            let other_item = Picked {
                item: single(other).ok_or(DiffPairError::NeedsTwo)?,
                from_active: false,
            };
            if active_is_left {
                (active_item, other_item)
            } else {
                (other_item, active_item)
            }
        }
        _ => return Err(DiffPairError::TooManyMarked),
    };
    if pair.0.item.is_dir() != pair.1.item.is_dir() {
        return Err(DiffPairError::KindMismatch);
    }
    Ok(pair)
}

/// ペインの 1 件 = マークがちょうど 1 件ならそれ、0 件ならカーソル。
fn single<T: Clone>(pane: &PaneSelection<T>) -> Option<T> {
    match pane.marked.as_slice() {
        [one] => Some(one.clone()),
        [] => pane.cursor.clone(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Item(&'static str, bool);

    impl DiffCandidate for Item {
        fn is_dir(&self) -> bool {
            self.1
        }
    }

    fn f(name: &'static str) -> Item {
        Item(name, false)
    }

    fn pane(marked: &[Item], cursor: Option<Item>) -> PaneSelection<Item> {
        PaneSelection {
            marked: marked.to_vec(),
            cursor,
        }
    }

    #[test]
    fn two_marked_in_active_are_used_in_list_order() {
        let active = pane(&[f("a"), f("b")], Some(f("c")));
        let other = pane(&[], Some(f("z")));
        assert_eq!(
            select_pair(&active, Some(&other), false),
            Ok((f("a"), f("b")))
        );
    }

    #[test]
    fn three_marked_is_too_many() {
        let active = pane(&[f("a"), f("b"), f("c")], None);
        assert_eq!(
            select_pair(&active, None, true),
            Err(DiffPairError::TooManyMarked)
        );
    }

    #[test]
    fn single_pane_without_two_marks_needs_two() {
        let active = pane(&[], Some(f("a")));
        assert_eq!(
            select_pair(&active, None, true),
            Err(DiffPairError::NeedsTwo)
        );
    }

    #[test]
    fn single_pane_one_mark_needs_two() {
        let active = pane(&[f("a")], Some(f("a")));
        assert_eq!(
            select_pair(&active, None, true),
            Err(DiffPairError::NeedsTwo)
        );
    }

    #[test]
    fn cursor_items_of_both_panes_left_pane_first() {
        let active = pane(&[], Some(f("active")));
        let other = pane(&[], Some(f("other")));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Ok((f("active"), f("other")))
        );
        assert_eq!(
            select_pair(&active, Some(&other), false),
            Ok((f("other"), f("active")))
        );
    }

    #[test]
    fn one_mark_each_side_uses_marks() {
        let active = pane(&[f("am")], Some(f("ac")));
        let other = pane(&[f("om")], Some(f("oc")));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Ok((f("am"), f("om")))
        );
    }

    #[test]
    fn active_mark_plus_other_cursor() {
        let active = pane(&[f("am")], Some(f("ac")));
        let other = pane(&[], Some(f("oc")));
        assert_eq!(
            select_pair(&active, Some(&other), false),
            Ok((f("oc"), f("am")))
        );
    }

    #[test]
    fn other_two_marks_is_ambiguous() {
        let active = pane(&[], Some(f("a")));
        let other = pane(&[f("x"), f("y")], Some(f("x")));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Err(DiffPairError::OtherTooManyMarked)
        );
    }

    #[test]
    fn missing_cursor_needs_two() {
        let active = pane(&[], None);
        let other = pane(&[], Some(f("o")));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Err(DiffPairError::NeedsTwo)
        );
        assert_eq!(
            select_pair(&other, Some(&active), true),
            Err(DiffPairError::NeedsTwo)
        );
    }

    #[test]
    fn file_and_dir_mismatch_rejected() {
        let active = pane(&[], Some(f("a")));
        let other = pane(&[], Some(Item("d", true)));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Err(DiffPairError::KindMismatch)
        );
        // 2 件マークの経路にも種別検査は掛かる。
        let marked = pane(&[f("a"), Item("d", true)], None);
        assert_eq!(
            select_pair(&marked, None, true),
            Err(DiffPairError::KindMismatch)
        );
    }

    #[test]
    fn two_dirs_allowed() {
        let active = pane(&[], Some(Item("d1", true)));
        let other = pane(&[], Some(Item("d2", true)));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Ok((Item("d1", true), Item("d2", true)))
        );
    }

    /// 出所は規則と一致する: 2 件マークなら両方アクティブ、そうでなければ左右それぞれの
    /// ペインから（アクティブが右なら左は反対側のペイン）。
    #[test]
    fn origin_follows_the_pane_each_item_came_from() {
        let two = pane(&[f("a"), f("b")], None);
        let (l, r) = select_pair_with_origin(&two, Some(&pane(&[], Some(f("z")))), false).unwrap();
        assert!(l.from_active && r.from_active);

        let active = pane(&[], Some(f("act")));
        let other = pane(&[], Some(f("oth")));
        let (l, r) = select_pair_with_origin(&active, Some(&other), true).unwrap();
        assert_eq!((l.item, l.from_active), (f("act"), true));
        assert_eq!((r.item, r.from_active), (f("oth"), false));

        // アクティブが右ペイン。マーク 1 件のアクティブ側は右、カーソルの反対側は左。
        let active = pane(&[f("mark")], Some(f("cur")));
        let (l, r) = select_pair_with_origin(&active, Some(&other), false).unwrap();
        assert_eq!((l.item, l.from_active), (f("oth"), false));
        assert_eq!((r.item, r.from_active), (f("mark"), true));
    }
}
