//! ジャンプリスト（#799）に載せる 2 カテゴリの組み立て。
//!
//! 「最近」は [`HistoryManager`](super::history_manager) の訪問履歴、「ピン留め」は
//! [`PinnedFolderManager`](super::pinned_folder_manager) の一覧を元にする。どちらも
//! `VirtualPath` の正規 URL（`to_canonical_url()`）の配列で受け取り、表示名・ツールチップ・
//! 起動引数を決めて [`JumpListCategory`] へ落とす。
//!
//! Win32 には触れない純粋な組み立てなので、そのままユニットテストできる。OS への登録は
//! [`infrastructure::jump_list`](crate::infrastructure::jump_list)。

use crate::domain::jump_list::{JumpListCategory, JumpListItem};
use crate::domain::virtual_path::VirtualPath;

/// 1 カテゴリに載せる項目数の上限。
///
/// ジャンプリストの表示枠はユーザー設定（タスクバーの「ジャンプ リストに表示する最近使った
/// 項目の数」）次第で、溢れた分は単に表示されない。履歴側の保持数（`HistoryManager` の
/// `MAX_HISTORY`）と揃えておき、無制限に積まない。
const MAX_ITEMS_PER_CATEGORY: usize = 10;

/// 「ピン留め」「最近」の 2 カテゴリを組み立てる。
///
/// - `pinned` / `recent` はいずれも `VirtualPath::to_canonical_url()` の文字列（`recent` は
///   新しい順）。
/// - `recent_enabled` が false なら「最近」を丸ごと落とす（プライバシー設定。既に公開済みの
///   履歴も、これを反映して再公開することで消える）。
///
/// **ピン留め済みの場所は「最近」から除く**。同じメニューに同じ場所が 2 度出ると選びにくく、
/// Explorer のジャンプリストも同じ扱いをする。
///
/// 見出し（`pinned://` 等）とシェル名前空間は
/// [`is_real_location`](super::navigator::is_real_location) で除外する。ピン留め可否と同じ
/// 判定を共有しており、「ピン留めできたのにジャンプリストに出ない」を起こさない。
/// 一覧に同じ場所が複数あれば先頭だけを残す（config の手編集や正規化前の履歴に備える）。
pub fn build_categories(
    pinned: &[String],
    recent: &[String],
    recent_enabled: bool,
) -> Vec<JumpListCategory> {
    let pinned_items = build_items(pinned, &[]);
    let mut categories = Vec::new();
    if !pinned_items.is_empty() {
        categories.push(JumpListCategory {
            title: crate::fl!("jump-list-pinned"),
            items: pinned_items.clone(),
        });
    }
    if recent_enabled {
        let recent_items = build_items(recent, &pinned_items);
        if !recent_items.is_empty() {
            categories.push(JumpListCategory {
                title: crate::fl!("jump-list-recent"),
                items: recent_items,
            });
        }
    }
    categories
}

/// 正規 URL の配列を項目列へ変換する。`exclude` と重複するもの、自身の重複、対象外の場所を
/// 落とし、上限で打ち切る。
fn build_items(urls: &[String], exclude: &[JumpListItem]) -> Vec<JumpListItem> {
    let mut items: Vec<JumpListItem> = Vec::new();
    for url in urls {
        if items.len() >= MAX_ITEMS_PER_CATEGORY {
            break;
        }
        let Some(item) = to_item(url) else {
            continue;
        };
        let duplicated = |existing: &JumpListItem| existing.argument == item.argument;
        if items.iter().any(duplicated) || exclude.iter().any(duplicated) {
            continue;
        }
        items.push(item);
    }
    items
}

/// 正規 URL 1 件を項目へ変換する。ジャンプリストに載せない場所なら `None`。
fn to_item(canonical_url: &str) -> Option<JumpListItem> {
    let vpath = VirtualPath::from_string(canonical_url);
    if !super::navigator::is_real_location(&vpath) {
        return None;
    }
    let description = vpath.address_bar_path();
    // 表示名はフォルダー名。ドライブルート（`C:\`）のように名前を持たない場所は全体表記。
    let title = vpath.file_name().unwrap_or_else(|| description.clone());
    Some(JumpListItem {
        title,
        description,
        argument: argument_for(&vpath),
    })
}

/// 項目クリック時に NextFiler へ渡す引数 1 個ぶんの文字列。
///
/// **実体のあるローカル／UNC パスはネイティブ表記のまま**渡す。`to_canonical_url()` は
/// `file:///C:/foo` を返すが、これは項目のプロパティなどユーザーの目に触れうるうえ、
/// 生の URL 形をコマンドラインに出す必然性が無い。ネイティブ表記でも
/// [`classify_paths`](crate::infrastructure::single_instance::classify_paths) が
/// `is_dir()` で「開ける場所」と判定して `ShowFolders` へ入る。
///
/// それ以外（クラウド・アーカイブ・検索結果・クラウド疑似ルート）はネイティブ表記が存在
/// しないので正規 URL を渡す。こちらは `://` を含むため
/// [`is_non_physical_arg`](crate::infrastructure::single_instance) 側の 3 述語
/// （完全修飾の除外・`from_string` での解決・「開ける場所」への分類）が揃って効く（#1078）。
///
/// 分岐条件は `to_canonical_url()` が内部で持つもの（`Physical` でも `://` を含む文字列は
/// `file://` 化せずそのまま返す）と同一。クラウド疑似ルート（`onedrive-root://` 等）は
/// `Physical` に格納されているため、`Physical` かどうかだけでは分けられない。
fn argument_for(vpath: &VirtualPath) -> String {
    match vpath {
        VirtualPath::Physical(path) => {
            let native = path.to_string_lossy();
            if native.contains("://") {
                vpath.to_canonical_url()
            } else {
                native.into_owned()
            }
        }
        other => other.to_canonical_url(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(categories: &[JumpListCategory]) -> Vec<Vec<&str>> {
        categories
            .iter()
            .map(|c| c.items.iter().map(|i| i.argument.as_str()).collect())
            .collect()
    }

    /// ローカルパスの引数はネイティブ表記（`file://` を出さない）。表示名はフォルダー名、
    /// ツールチップは全体表記。
    #[test]
    fn local_paths_use_native_notation() {
        let categories = build_categories(&[r"file:///C:/Users/foo".to_string()], &[], true);
        let item = &categories[0].items[0];
        assert_eq!(item.argument, r"C:\Users\foo");
        assert_eq!(item.title, "foo");
        assert_eq!(item.description, r"C:\Users\foo");
    }

    /// UNC パスもネイティブ表記のまま渡す。
    #[test]
    fn unc_paths_use_native_notation() {
        let categories = build_categories(&[r"file://server/share/dir".to_string()], &[], true);
        assert_eq!(categories[0].items[0].argument, r"\\server\share\dir");
    }

    /// 名前を持たないドライブルートは全体表記を表示名にする（空文字列にしない。空のタイトルは
    /// メニュー項目として意味を成さない）。
    #[test]
    fn drive_root_falls_back_to_full_notation_for_title() {
        let categories = build_categories(&[r"file:///C:/".to_string()], &[], true);
        let item = &categories[0].items[0];
        assert_eq!(item.argument, r"C:\");
        assert!(!item.title.is_empty(), "タイトルが空になってはいけない");
    }

    /// ネイティブ表記を持たない場所（クラウド）は正規 URL を引数にする。`from_string` で
    /// 復元できる形でなければ、クリックしても開けない。
    #[test]
    fn cloud_paths_use_canonical_url() {
        let url = "gdrive://root:Google%20Drive";
        let categories = build_categories(&[url.to_string()], &[], true);
        let argument = &categories[0].items[0].argument;
        assert_eq!(argument, url);
        assert_eq!(
            VirtualPath::from_string(argument),
            VirtualPath::from_string(url),
            "引数は from_string で元の場所へ戻るべき"
        );
    }

    /// クラウド疑似ルートは `Physical` に入っているが、ネイティブ表記が無いので正規 URL を渡す。
    #[test]
    fn cloud_pseudo_roots_use_canonical_url() {
        let categories = build_categories(&["onedrive-root://".to_string()], &[], true);
        assert_eq!(categories[0].items[0].argument, "onedrive-root://");
    }

    /// セクション見出しとシェル名前空間は載せない（ピン留め可否と同じ判定）。
    #[test]
    fn skips_section_roots_and_shell_paths() {
        let categories = build_categories(
            &[
                "pinned://".to_string(),
                "drives://".to_string(),
                "shell://::{645FF040-5081-101B-9F08-00AA002F954E}".to_string(),
            ],
            &[],
            true,
        );
        assert!(
            categories.is_empty(),
            "見出しだけなら空になるべき: {categories:?}"
        );
    }

    /// ピン留め済みの場所は「最近」に重ねて出さない。
    #[test]
    fn recent_excludes_pinned_locations() {
        let categories = build_categories(
            &[r"file:///C:/a".to_string()],
            &[r"file:///C:/a".to_string(), r"file:///C:/b".to_string()],
            true,
        );
        assert_eq!(arguments(&categories), vec![vec![r"C:\a"], vec![r"C:\b"]]);
    }

    /// 同一カテゴリ内の重複は先頭だけを残す（順序は保つ）。
    #[test]
    fn deduplicates_within_a_category() {
        let categories = build_categories(
            &[],
            &[
                r"file:///C:/a".to_string(),
                r"file:///C:/b".to_string(),
                r"file:///C:/a".to_string(),
            ],
            true,
        );
        assert_eq!(arguments(&categories), vec![vec![r"C:\a", r"C:\b"]]);
    }

    /// カテゴリの並びは「ピン留め」→「最近」。
    #[test]
    fn pinned_category_comes_first() {
        let categories = build_categories(
            &[r"file:///C:/pin".to_string()],
            &[r"file:///C:/recent".to_string()],
            true,
        );
        assert_eq!(categories.len(), 2);
        assert_eq!(categories[0].items[0].argument, r"C:\pin");
        assert_eq!(categories[1].items[0].argument, r"C:\recent");
    }

    /// プライバシー設定オフでは「最近」を丸ごと落とす。ピン留めは残す（ユーザーが明示的に
    /// 登録したもので、記録の話ではない）。
    #[test]
    fn disabling_recent_drops_only_that_category() {
        let categories = build_categories(
            &[r"file:///C:/pin".to_string()],
            &[r"file:///C:/recent".to_string()],
            false,
        );
        assert_eq!(arguments(&categories), vec![vec![r"C:\pin"]]);
    }

    /// 上限で打ち切る。
    #[test]
    fn caps_items_per_category() {
        let recent: Vec<String> = (0..MAX_ITEMS_PER_CATEGORY + 5)
            .map(|i| format!("file:///C:/dir{i}"))
            .collect();
        let categories = build_categories(&[], &recent, true);
        assert_eq!(categories[0].items.len(), MAX_ITEMS_PER_CATEGORY);
        assert_eq!(categories[0].items[0].argument, r"C:\dir0");
    }

    /// 載せるものが何も無ければカテゴリを作らない（空の見出しを公開しない）。
    #[test]
    fn produces_no_categories_when_nothing_to_show() {
        assert!(build_categories(&[], &[], true).is_empty());
    }
}
