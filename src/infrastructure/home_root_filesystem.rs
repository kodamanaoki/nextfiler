//! 「ホーム」（`home://`）の疑似 FS（#681）。
//!
//! 新規タブ／ツリー最上段の「ホーム」が指す疑似ルート。Explorer の「ホーム」・Files の
//! 「Home」に相当する**カード型のホーム画面**（ドライブ／ピン留め／最近のファイル）を
//! 表示する場所で、#656 の `drives://` / `cloud://` / `pinned://` と同型のセクション疑似
//! ルートとして [`scheme_registry`](crate::application::navigator::scheme_registry) に載る。
//! これによりアドレスバー・タブ・履歴・argv・ジャンプリスト判定が既存経路のまま動く。
//!
//! **直下の項目は持たない**（[`build_home_children`] は常に空）。ホームの中身はディレクトリ
//! 列挙ではなくカードビュー（`presentation::components::home_view`）が
//! [`HomeModel`](crate::application::home_model::HomeModel) から直接描くもので、一覧に同じ
//! ものを二重に持たせると「どちらが正か」が生まれる。ツリー上でも展開トグルを持たない
//! （Explorer のナビゲーションペインのホームと同じ）。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::file_system::FileItem;

/// `home://` 疑似パス本体。
pub const HOME_ROOT_PATH: &str = "home://";

/// 「ホーム」（`home://`）直下の項目を構築する（#681）。
///
/// **常に空**。中身はカードビューが [`HomeModel`](crate::application::home_model::HomeModel)
/// から描くため、列挙側には何も置かない。統合疑似 FS
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) へ
/// クロージャで注入される。
pub fn build_home_children() -> Vec<FileItem> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ホームは列挙ではなくカードで見せる。ここに項目を足すと、カードと一覧という
    /// 2 つの表示ソースができてしまう。
    #[test]
    fn test_home_lists_nothing() {
        assert!(build_home_children().is_empty());
    }
}
