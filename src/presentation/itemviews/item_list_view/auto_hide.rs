//! ペイン幅に応じた列の自動非表示（#1422）。
//!
//! 詳細表示には横スクロールが無く、名前列も固定幅なので、ペインが狭いと右側の列が画面外で
//! 切れる。そこで列ごとの隠す優先度（[`columns::hide_priority`]）に従い、列幅の合計が
//! クライアント幅を超えるあいだ、優先度の低い列から（名前列以外を）描画対象から外す。
//!
//! 判定規則は [`effective_columns`] の doc を参照。結果は入力（列構成とクライアント幅）だけで
//! 決まる純関数なので、ペインを広げれば隠れた列は戻り、往復しても状態は残らない。手動の可視
//! 集合（`visible_columns`）には触れない。クライアント幅 0 は未確定（作成直後など）として
//! 何も隠さない。

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use super::super::columns;
use super::super::layouter::ColumnSpec;

/// 列の自動非表示が有効か——**プロセス全体で 1 つ**（`autofit` の `AUTO_FIT` と同じ位置づけ）。
/// 初期値は設定の既定と同じ定数から取る（起動直後、設定を読み込む前に走るコードが別の既定で
/// 動かないようにするため。`autofit` の `AUTO_FIT` と同じ, #1422）。
static AUTO_HIDE: AtomicBool = AtomicBool::new(crate::domain::config::DEFAULT_AUTO_HIDE_COLUMNS);

/// 列の自動非表示（#1422）が有効か。
pub fn auto_hide_columns_enabled() -> bool {
    AUTO_HIDE.load(AtomicOrdering::Relaxed)
}

/// 列の自動非表示の有効/無効を設定する。起動時の設定反映と、設定ダイアログでの変更時に呼ぶ。
/// **開いているビューへの反映は呼び出し側の仕事**。
pub fn set_auto_hide_columns_enabled(enabled: bool) {
    AUTO_HIDE.store(enabled, AtomicOrdering::Relaxed);
}

/// クライアント幅 `client_width` に収まるよう、隠す列を除いた列構成を返す。
///
/// - `client_width <= 0` は未確定として `specs` をそのまま返す。
/// - 幅の合計が `client_width` 以下（ちょうど等しい場合を含む）ならそのまま。
/// - 超えていれば、[`columns::hide_priority`] が `Some` の列のうち最も先に隠す（値が最小の）列を
///   1 つずつ除き、収まるか隠せる列が尽きるまで繰り返す。名前列（`None`）は決して除かない。
/// - 残った列は元の並び順を保つ。
///
/// 有効/無効の旗（[`auto_hide_columns_enabled`]）はここでは見ない。旗の判定は呼び出し側の責務。
pub(super) fn effective_columns(specs: &[ColumnSpec], client_width: i32) -> Vec<ColumnSpec> {
    let mut kept: Vec<ColumnSpec> = specs.to_vec();
    if client_width <= 0 {
        return kept;
    }
    let mut total: i64 = kept.iter().map(|s| i64::from(s.width)).sum();
    while total > i64::from(client_width) {
        let victim = kept
            .iter()
            .enumerate()
            .filter_map(|(i, s)| columns::hide_priority(s.column).map(|p| (p, i)))
            .min();
        let Some((_, index)) = victim else { break };
        total -= i64::from(kept[index].width);
        kept.remove(index);
    }
    kept
}

/// テストの間だけ列の自動非表示の有効/無効を固定する RAII ガード（#1422）。
///
/// フラグはプロセス全体で 1 つなので、専用の `Mutex` で直列化し、`Drop` で元の値へ戻す
/// （`autofit::AutoFitGuard` と同じ形）。
#[cfg(test)]
pub(crate) struct AutoHideGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: bool,
}

#[cfg(test)]
impl AutoHideGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // 別のテストが panic して毒されていても、守っているのは単なる bool なので続行できる。
        let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = auto_hide_columns_enabled();
        set_auto_hide_columns_enabled(enabled);
        Self {
            _lock: lock,
            previous,
        }
    }
}

#[cfg(test)]
impl Drop for AutoHideGuard {
    fn drop(&mut self) {
        set_auto_hide_columns_enabled(self.previous);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::itemviews::columns::{
        CREATED, LOCATION, MODIFIED, NAME, SIZE, TYPE, ZONE,
    };

    fn spec(column: columns::ColumnId, width: i32) -> ColumnSpec {
        ColumnSpec {
            column,
            width,
            right_aligned: false,
        }
    }

    fn ids(specs: &[ColumnSpec]) -> Vec<columns::ColumnId> {
        specs.iter().map(|s| s.column).collect()
    }

    fn basic() -> Vec<ColumnSpec> {
        vec![
            spec(NAME, 240),
            spec(SIZE, 100),
            spec(TYPE, 120),
            spec(MODIFIED, 152),
        ]
    }

    #[test]
    fn fits_keeps_all() {
        let specs = basic();
        assert_eq!(effective_columns(&specs, 1000), specs);
    }

    #[test]
    fn hides_lowest_priority_first() {
        // 合計 612。種類（120）を外して 492、サイズ（100）を外して 392 ≤ 450。
        let out = effective_columns(&basic(), 450);
        assert_eq!(ids(&out), vec![NAME, MODIFIED]);
    }

    #[test]
    fn name_never_hidden() {
        let specs = vec![spec(NAME, 240), spec(SIZE, 100), spec(MODIFIED, 152)];
        let out = effective_columns(&specs, 100);
        assert_eq!(ids(&out), vec![NAME]);
    }

    #[test]
    fn zero_width_hides_nothing() {
        let specs = basic();
        assert_eq!(effective_columns(&specs, 0), specs);
        assert_eq!(effective_columns(&specs, -5), specs);
    }

    #[test]
    fn widening_restores() {
        let specs = basic();
        let narrow = effective_columns(&specs, 300);
        assert_ne!(narrow, specs);
        let wide = effective_columns(&specs, 2000);
        assert_eq!(wide, specs);
        assert_eq!(effective_columns(&specs, 300), narrow);
    }

    #[test]
    fn order_is_preserved() {
        // ゾーン（最優先で隠す）だけが落ち、残りは元の順。
        let specs = vec![
            spec(NAME, 240),
            spec(ZONE, 160),
            spec(MODIFIED, 152),
            spec(CREATED, 152),
            spec(LOCATION, 260),
        ];
        let out = effective_columns(&specs, 240 + 152 + 152 + 260);
        assert_eq!(ids(&out), vec![NAME, MODIFIED, CREATED, LOCATION]);
    }

    #[test]
    fn exact_fit_keeps_all() {
        let specs = basic();
        assert_eq!(effective_columns(&specs, 612), specs);
        assert_ne!(effective_columns(&specs, 611), specs);
    }
}
