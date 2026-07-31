//! タスクバーのジャンプリスト（#799）の項目モデルと公開の抽象。
//!
//! 「最近」「ピン留め」の 2 カテゴリを Windows のタスクバーへ載せる。組み立て（どのパスを
//! どの順で載せるか）は application 層、実際の登録（`ICustomDestinationList`）は
//! infrastructure 層が持ち、ここは両者が受け渡す**データと契約**だけを定義する
//! （[`shortcut`](crate::domain::shortcut) と同じ型）。
//!
//! 項目は「NextFiler を引数付きで起動する」ショートカットとして登録される。引数は
//! `virtual_path_from_arg`（#1078）が解釈できる 1 個のパス文字列で、組み立て側が
//! 決める（[`JumpListItem::argument`]）。

/// ジャンプリストの 1 項目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpListItem {
    /// メニューに出る項目名。フォルダー名のような短い表示名を入れる。
    pub title: String,
    /// ツールチップに出る場所の全体表記（ローカルはネイティブ表記、クラウドは URL）。
    pub description: String,
    /// 起動引数 1 個ぶんの文字列（コマンドライン用のクォート前）。
    ///
    /// 受け側（`command_from_args` → `virtual_path_from_arg`）が解釈できる形であること。
    /// 同一性の判定（ユーザーが消した項目の照合）にもこの文字列を使う。
    pub argument: String,
}

/// ジャンプリストの 1 カテゴリ（見出し + 項目）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpListCategory {
    /// 見出し（ローカライズ済み）。
    pub title: String,
    pub items: Vec<JumpListItem>,
}

/// 組み立て済みのジャンプリストを OS へ公開するバックエンド。
///
/// 実装は infrastructure 層（`ICustomDestinationList`）。公開はシェルへのプロセス間呼び出しと
/// ディスク書き込みを伴うため、実装側で UI スレッド外へ逃がす前提でよい。**呼び出しは
/// 失敗を返さない**（ジャンプリストの登録に失敗してもファイラーの操作は続行できるべきで、
/// 呼び出し側にエラー処理を強いる価値が無い。失敗はログに落とす）。
pub trait JumpListPublisher: Send + Sync {
    /// ジャンプリストを `categories` の内容で置き換える。空のカテゴリは実装側が落とす。
    fn publish(&self, categories: Vec<JumpListCategory>);
}

/// 何もしない [`JumpListPublisher`]。テストとジャンプリストを持たない構成用。
pub struct NoopJumpListPublisher;

impl JumpListPublisher for NoopJumpListPublisher {
    fn publish(&self, _categories: Vec<JumpListCategory>) {}
}

/// ユーザーがジャンプリストから消した項目（`GetRemovedDestinations`）を取り除く。
///
/// `ICustomDestinationList` の契約で、**消された項目を再び載せると `AppendCategory` が失敗し、
/// そのカテゴリごと表示されなくなる**。除外は毎回の公開前に行う必要がある（消された項目は
/// こちらの履歴・ピン一覧には残り続けるため）。
///
/// 照合は起動引数の文字列で行う。シェルが返すのはこちらが登録した `IShellLink` そのものなので
/// 通常は完全一致するが、ローカルパスは大小を区別しないファイルシステム由来なので ASCII の
/// 大小差は吸収する。項目が無くなったカテゴリは見出しだけが残らないよう捨てる。
pub fn retain_not_removed(
    categories: Vec<JumpListCategory>,
    removed_arguments: &[String],
) -> Vec<JumpListCategory> {
    categories
        .into_iter()
        .filter_map(|mut category| {
            category.items.retain(|item| {
                !removed_arguments
                    .iter()
                    .any(|removed| removed.eq_ignore_ascii_case(&item.argument))
            });
            (!category.items.is_empty()).then_some(category)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(argument: &str) -> JumpListItem {
        JumpListItem {
            title: argument.to_string(),
            description: argument.to_string(),
            argument: argument.to_string(),
        }
    }

    fn category(title: &str, arguments: &[&str]) -> JumpListCategory {
        JumpListCategory {
            title: title.to_string(),
            items: arguments.iter().copied().map(item).collect(),
        }
    }

    /// 消された項目だけが落ち、残りは順序を保つ。
    #[test]
    fn drops_removed_items_and_keeps_order() {
        let categories = vec![category("最近", &[r"C:\a", r"C:\b", r"C:\c"])];
        let filtered = retain_not_removed(categories, &[r"C:\b".to_string()]);
        assert_eq!(
            filtered,
            vec![category("最近", &[r"C:\a", r"C:\c"])],
            "消された項目だけが落ちるべき"
        );
    }

    /// ローカルパスの大小差は同一視する（`C:\A` と `c:\a` は同じ場所）。
    #[test]
    fn matches_removed_items_case_insensitively() {
        let categories = vec![category("最近", &[r"C:\Users\Foo"])];
        let filtered = retain_not_removed(categories, &[r"c:\users\foo".to_string()]);
        assert!(filtered.is_empty());
    }

    /// 全項目が消えたカテゴリは見出しごと落とす（空の見出しだけが残ると不格好で、
    /// `AppendCategory` に空コレクションを渡すことにもなる）。
    #[test]
    fn drops_categories_that_became_empty() {
        let categories = vec![
            category("最近", &[r"C:\a"]),
            category("ピン留め", &[r"C:\b"]),
        ];
        let filtered = retain_not_removed(categories, &[r"C:\a".to_string()]);
        assert_eq!(filtered, vec![category("ピン留め", &[r"C:\b"])]);
    }

    /// 消された項目が無ければそのまま通る。
    #[test]
    fn keeps_everything_when_nothing_was_removed() {
        let categories = vec![category("最近", &[r"C:\a"])];
        assert_eq!(retain_not_removed(categories.clone(), &[]), categories);
    }
}
