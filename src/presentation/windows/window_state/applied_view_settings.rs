//! この窓の一覧・ツリーへ反映済みの表示設定（#2384）。
//!
//! 自然順ソート（#1357）と常時オートフィット（#1829）の旗はプロセスに 1 つだが、設定 OK は
//! 全窓へ配られ、各窓が自分のタブへ反映する。旗と `want` を比べて「同値なら何もしない」と
//! すると、1 窓目が旗を立て替えた後の 2 窓目以降は自分のタブへ反映しない。そこで旗は無条件に
//! 立て、反映の要否は窓ごとのこの値との差分で決める（`GlobalHideState` / `WatchState` と同じ形）。

/// この窓が一覧・ツリーへ反映済みの表示設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedViewSettings {
    /// 反映済みの自然順ソート。
    pub natural_sort: bool,
    /// 反映済みの常時オートフィット。
    pub auto_fit_columns: bool,
}

impl AppliedViewSettings {
    /// 今のプロセス共通の旗を読む。窓の一覧・ツリーは構築時の旗で作られるので、窓を作った
    /// 時点の旗が「反映済みの値」の初期値になる。
    pub fn from_current_flags() -> Self {
        Self {
            natural_sort: crate::application::name_sort::natural_sort_enabled(),
            auto_fit_columns:
                crate::presentation::itemviews::item_list_view::auto_fit_columns_enabled(),
        }
    }
}

/// `derive(Default)`（false 固定）にしない。旗 on で起動した窓の初期値が false だと、初回 OK
/// （on のまま）で無駄に全件を並べ替えてしまう。テストは旗のガードを立ててから state を作る
/// 前提で、その旗を読む。
impl Default for AppliedViewSettings {
    fn default() -> Self {
        Self::from_current_flags()
    }
}
