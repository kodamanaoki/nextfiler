//! ファイルタイプサマリー（#1467）— 一覧の項目を拡張子別に数える。
//!
//! ステータスバーは「N 件 / 選択 M 件 S バイト」までしか言わないので、「この 3 万件の内訳は
//! 何か」「容量を食っているのはどの種類か」に答えられなかった。ここは**既に列挙済みの
//! [`FileItem`] を畳むだけ**の純粋な集計で、I/O を一切しない。走査量は項目数ぶんなので UI
//! スレッドから同期で呼べる（配下まで数える #39 とは別物——あちらは列挙が要るのでジョブ）。
//!
//! # 数え方の約束
//!
//! - **`..` は数えない**。件数にもサイズにも入れないのはステータスバーの選択サマリ
//!   （[`summarize_selection`](crate::presentation::utils::summarize_selection)）と同じ規則で、
//!   `..` は今いる場所の中身ではないため。
//! - **フォルダーは 1 行にまとめ、サイズを数えない**。一覧が持つ `FileItem::size` は
//!   フォルダー自身のサイズ（多くの FS で 0）でしかなく、足すと「フォルダーはすべて空」に
//!   見える。配下を数えるのはフォルダーサイズ計算（#39）の役目で、表示側は合計の代わりに
//!   「数えていない」と出す。
//! - **拡張子は実名から取る**（[`FileItem::extension_str`]）。`path` から取ると Google Drive /
//!   Box のようなフラット ID の FS で `gdrive://{id}` を見ることになり、拡張子がまるごと
//!   消える（#650 / #865 と同じ理由）。
//! - **大文字小文字は畳む**。`.JPG` と `.jpg` を別の行に出すと、同じ種類が 2 か所に分かれて
//!   合計が読めなくなる。
//!
//! グループ（実行 / 画像 / …）は [`FileTypeGroup`] から引く。拡張子表をここに写すと、
//! 片方だけ更新して素通りする事故（#866 の型）が起きる。

use crate::domain::FileItem;
use crate::domain::file_system::FileType;
use crate::domain::file_type_group::FileTypeGroup;
use std::collections::HashMap;

/// 集計行の見出し。
///
/// 並べ替えの最終タイブレークに使うため `Ord` を導出している（フォルダー → 拡張子なし →
/// 拡張子の辞書順）。同じ件数・同じサイズの行が実行のたびに入れ替わらないようにするための
/// ものであって、表示順そのものは [`FileTypeSummary::rows`] の doc を参照。
#[derive(Clone, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub enum SummaryKey {
    /// フォルダー（種類を問わず 1 行にまとめる）。
    Folder,
    /// 拡張子を持たないファイル（`README` / `.gitignore` など）。
    NoExtension,
    /// 拡張子（小文字・ドットなし）。
    Extension(String),
}

/// 集計行 1 件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeSummaryRow {
    pub key: SummaryKey,
    /// 拡張子グループ。表に載っていない拡張子と「拡張子なし」は `None`。
    pub group: Option<FileTypeGroup>,
    pub count: usize,
    /// 合計サイズ。フォルダー行は常に 0（数えていない。モジュールドキュメント参照）。
    pub size: u64,
}

/// 集計結果一式。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileTypeSummary {
    /// 表示順の行。**フォルダー行を先頭に固定**し、以降はサイズ降順 → 件数降順 →
    /// [`SummaryKey`] 昇順で並べる。
    ///
    /// フォルダーを先頭に置くのは一覧の並び（フォルダーが先）と揃えるためで、サイズを
    /// 数えていないフォルダー行がサイズ降順の最下段に沈むと「フォルダーは 0 バイト」と
    /// 読めてしまうのも避けている。
    pub rows: Vec<TypeSummaryRow>,
    /// 数えた項目数（フォルダーを含む。`..` は含まない）。
    pub total_count: usize,
    /// 合計サイズ（ファイルのみ）。
    pub total_size: u64,
    /// フォルダーの件数（`rows` の先頭行と同じ値。0 なら行そのものが無い）。
    pub folder_count: usize,
}

impl FileTypeSummary {
    /// 1 件も数えなかったか。
    pub fn is_empty(&self) -> bool {
        self.total_count == 0
    }

    /// `size` が合計に占める割合（0.0〜1.0）。合計が 0 バイトなら 0.0。
    ///
    /// 0 除算を各表示側で気にしなくて済むよう、割る場所をここ 1 か所にしてある。
    pub fn size_ratio(&self, size: u64) -> f64 {
        if self.total_size == 0 {
            return 0.0;
        }
        size as f64 / self.total_size as f64
    }
}

/// 項目列を畳んで集計する。`..` は数えない（モジュールドキュメント参照）。
///
/// 一覧のモデルは参照のまま走査できる（`for_each_item`）ので、`FileItem` を複製せず
/// 参照のイテレーターを取る。
pub fn summarize<'a>(items: impl Iterator<Item = &'a FileItem>) -> FileTypeSummary {
    let mut folder_count = 0usize;
    let mut total_count = 0usize;
    let mut total_size = 0u64;
    // 拡張子 → (件数, サイズ)。行数は高々「そのフォルダーに現れた拡張子の種類数」。
    let mut files: HashMap<SummaryKey, (usize, u64)> = HashMap::new();

    for item in items {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        total_count += 1;
        if item.is_dir() {
            folder_count += 1;
            continue;
        }
        let key = match item.extension_str() {
            Some(ext) if !ext.is_empty() => SummaryKey::Extension(ext.to_lowercase()),
            // `Path::extension` は `.gitignore` を拡張子なしと見る（先頭のドットは
            // 区切りではない）。`foo.` のように空になる場合も同じ扱いにする。
            _ => SummaryKey::NoExtension,
        };
        let entry = files.entry(key).or_insert((0, 0));
        entry.0 += 1;
        // 一覧のサイズは FS 由来なので、合計が u64 を溢れる状況は現実には無い。それでも
        // 飽和させるのは、溢れた瞬間に debug ビルドだけ落ちる差を作らないため。
        entry.1 = entry.1.saturating_add(item.size);
        total_size = total_size.saturating_add(item.size);
    }

    let mut rows: Vec<TypeSummaryRow> = files
        .into_iter()
        .map(|(key, (count, size))| TypeSummaryRow {
            group: group_of(&key),
            key,
            count,
            size,
        })
        .collect();
    // サイズ降順 → 件数降順 → キー昇順。最後のキー比較は同点の行の並びを実行ごとに
    // 揺らさないためのもの（`HashMap` の反復順はそのままでは不定）。
    rows.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.key.cmp(&b.key))
    });
    if folder_count > 0 {
        rows.insert(
            0,
            TypeSummaryRow {
                key: SummaryKey::Folder,
                group: Some(FileTypeGroup::Folder),
                count: folder_count,
                size: 0,
            },
        );
    }

    FileTypeSummary {
        rows,
        total_count,
        total_size,
        folder_count,
    }
}

/// 行の見出しに対応する拡張子グループ。
fn group_of(key: &SummaryKey) -> Option<FileTypeGroup> {
    match key {
        SummaryKey::Folder => Some(FileTypeGroup::Folder),
        SummaryKey::NoExtension => None,
        SummaryKey::Extension(ext) => FileTypeGroup::for_extension(ext),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// `path` は**拡張子を持たない不透明な識別子**にしてある（Google Drive / Box のフラット
    /// ID を模したもの）。集計が `path` を見ていたら、拡張子の行はすべて消えて落ちる。
    fn item(name: &str, file_type: FileType, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("gdrive://{}", name.len())),
            file_type,
            size,
            None,
            0,
        )
    }

    fn file(name: &str, size: u64) -> FileItem {
        item(name, FileType::File, size)
    }

    fn dir(name: &str) -> FileItem {
        // フォルダーでも一覧が値を持つことはある（数えないことの検証に使う）。
        item(name, FileType::Directory, 4096)
    }

    fn parent() -> FileItem {
        item("..", FileType::ParentDir, 999)
    }

    fn row<'a>(summary: &'a FileTypeSummary, key: &SummaryKey) -> &'a TypeSummaryRow {
        summary
            .rows
            .iter()
            .find(|r| &r.key == key)
            .unwrap_or_else(|| panic!("{key:?} の行が無い: {:?}", summary.rows))
    }

    #[test]
    fn counts_files_by_extension() {
        let items = [file("a.txt", 10), file("b.txt", 20), file("c.pdf", 100)];
        let s = summarize(items.iter());

        assert_eq!(s.total_count, 3);
        assert_eq!(s.total_size, 130);
        let txt = row(&s, &SummaryKey::Extension("txt".into()));
        assert_eq!((txt.count, txt.size), (2, 30));
        let pdf = row(&s, &SummaryKey::Extension("pdf".into()));
        assert_eq!((pdf.count, pdf.size), (1, 100));
    }

    #[test]
    fn extension_case_is_folded() {
        // `.JPG` と `.jpg` が別の行に出ると、同じ種類が 2 か所に分かれて合計が読めない。
        let items = [file("a.JPG", 1), file("b.jpg", 2), file("c.Jpg", 4)];
        let s = summarize(items.iter());

        assert_eq!(s.rows.len(), 1, "1 行にまとまるはず: {:?}", s.rows);
        let jpg = row(&s, &SummaryKey::Extension("jpg".into()));
        assert_eq!((jpg.count, jpg.size), (3, 7));
    }

    #[test]
    fn files_without_extension_share_one_row() {
        // `.gitignore` は「拡張子 gitignore」ではない（先頭のドットは区切りではない）。
        let items = [
            file("README", 1),
            file(".gitignore", 2),
            file("trailing.", 4),
        ];
        let s = summarize(items.iter());

        assert_eq!(s.rows.len(), 1, "1 行にまとまるはず: {:?}", s.rows);
        let none = row(&s, &SummaryKey::NoExtension);
        assert_eq!((none.count, none.size), (3, 7));
        assert_eq!(none.group, None);
    }

    #[test]
    fn folders_are_one_row_and_carry_no_size() {
        // 一覧が持つフォルダーのサイズを足すと「フォルダーはすべて空」に見える（#39 の領分）。
        let items = [dir("src"), dir("docs"), file("a.txt", 10)];
        let s = summarize(items.iter());

        assert_eq!(s.folder_count, 2);
        assert_eq!(s.total_count, 3);
        assert_eq!(s.total_size, 10, "フォルダーのサイズは合計に入らない");
        let folders = row(&s, &SummaryKey::Folder);
        assert_eq!((folders.count, folders.size), (2, 0));
    }

    #[test]
    fn parent_dir_is_not_counted() {
        let items = [parent(), file("a.txt", 10)];
        let s = summarize(items.iter());

        assert_eq!(s.total_count, 1);
        assert_eq!(s.total_size, 10);
        assert_eq!(s.folder_count, 0, "`..` はフォルダーとしても数えない");
        assert_eq!(s.rows.len(), 1);
    }

    #[test]
    fn folder_row_comes_first_even_though_it_has_no_size() {
        let items = [file("big.bin", 1000), dir("src")];
        let s = summarize(items.iter());

        assert_eq!(
            s.rows.first().map(|r| &r.key),
            Some(&SummaryKey::Folder),
            "サイズ降順に混ぜるとフォルダー行が最下段に沈み「0 バイト」に読める"
        );
    }

    #[test]
    fn rows_are_ordered_by_size_then_count_then_key() {
        let items = [
            file("a.txt", 10),
            file("b.txt", 10),
            file("c.zip", 500),
            // サイズ同点・件数同点は拡張子の辞書順（`HashMap` の反復順で揺らさない）。
            file("d.aaa", 20),
            file("e.bbb", 20),
        ];
        let s = summarize(items.iter());

        let keys: Vec<&SummaryKey> = s.rows.iter().map(|r| &r.key).collect();
        assert_eq!(
            keys,
            vec![
                &SummaryKey::Extension("zip".into()),
                &SummaryKey::Extension("txt".into()),
                &SummaryKey::Extension("aaa".into()),
                &SummaryKey::Extension("bbb".into()),
            ]
        );
    }

    #[test]
    fn group_comes_from_the_shared_table() {
        // 拡張子表を写さず `FileTypeGroup` から引いていることの門番（写すと #866 の型）。
        let items = [file("a.jpg", 1), file("b.zip", 1), file("c.unknownext", 1)];
        let s = summarize(items.iter());

        assert_eq!(
            row(&s, &SummaryKey::Extension("jpg".into())).group,
            Some(FileTypeGroup::Image)
        );
        assert_eq!(
            row(&s, &SummaryKey::Extension("zip".into())).group,
            Some(FileTypeGroup::Archive)
        );
        assert_eq!(
            row(&s, &SummaryKey::Extension("unknownext".into())).group,
            None,
            "表に無い拡張子はグループ無し"
        );
    }

    #[test]
    fn size_ratio_handles_an_all_zero_listing() {
        // 0 バイトのファイルばかりのフォルダーで 0 除算しない。
        let items = [file("a.txt", 0), file("b.txt", 0)];
        let s = summarize(items.iter());

        assert_eq!(s.total_size, 0);
        assert_eq!(s.size_ratio(0), 0.0);
    }

    #[test]
    fn size_ratio_is_the_share_of_the_total() {
        let items = [file("a.txt", 25), file("b.zip", 75)];
        let s = summarize(items.iter());

        assert!((s.size_ratio(25) - 0.25).abs() < f64::EPSILON);
    }

    #[test]
    fn an_empty_listing_yields_no_rows() {
        let s = summarize([].iter());

        assert!(s.is_empty());
        assert!(s.rows.is_empty());
    }

    #[test]
    fn totals_saturate_instead_of_overflowing() {
        // debug ビルドだけ落ちる差を作らない。
        let items = [file("a.bin", u64::MAX), file("b.bin", 10)];
        let s = summarize(items.iter());

        assert_eq!(s.total_size, u64::MAX);
        assert_eq!(row(&s, &SummaryKey::Extension("bin".into())).size, u64::MAX);
    }
}
