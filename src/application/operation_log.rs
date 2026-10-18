//! 永続操作ログ（#1449）に載せる「操作の対象」の型。
//!
//! ジョブ自身が [`FileJob::log_subjects`](crate::application::job_manager::FileJob::log_subjects)
//! で宣言し、完了通知で UI へ運ぶ。UI のラベルは要約（「a.txt ほか 3 件」）しか持たず、
//! Undo/Redo で投入されたジョブはラベルの合流点を通らないため、対象はジョブから取る。
//!
//! application 層の純粋な型だけを置く（I/O も `fl!` も使わない）。

use std::path::Path;

/// 1 件の操作に載せる項目の上限。超えた分は個別に持たず、件数（total）だけ残す。
pub const MAX_SUBJECT_ITEMS: usize = 1000;

/// 操作の対象 1 項目。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SubjectItem {
    /// 表示名。**パスから導かない**（フラット id 系 FS ではパスが id になる。
    /// `UnfinishedItem::name` と同じ規約）。ジョブが名前を持っていればそれを使い、
    /// 持っていなければ `path.file_name()` の lossy で代える。
    pub name: String,
    /// FS 境界形のパスを `to_string_lossy()` した文字列。
    pub path: String,
    /// 改名などで「行き先の 1 項目」が決まる操作だけ `Some`（改名後のパス）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

impl SubjectItem {
    /// 名前とパスから作る。
    pub fn of(name: impl Into<String>, path: &Path) -> Self {
        Self {
            name: name.into(),
            path: path.to_string_lossy().into_owned(),
            to: None,
        }
    }

    /// 名前を持たない項目。名前は `file_name()` の lossy、無ければパス全体。
    pub fn named_by_path(path: &Path) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        Self::of(name, path)
    }

    /// 改名（from から to）。
    pub fn renamed(name: impl Into<String>, from: &Path, to: &Path) -> Self {
        Self {
            to: Some(to.to_string_lossy().into_owned()),
            ..Self::of(name, from)
        }
    }
}

/// 1 件の操作の対象一式。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OperationSubjects {
    /// 先頭から最大 [`MAX_SUBJECT_ITEMS`] 件。
    pub items: Vec<SubjectItem>,
    /// 切り詰める前の項目数。
    pub total: usize,
    /// 宛先フォルダー（コピー・移動・展開の出力先、圧縮の書庫パスなど）。無い操作は `None`。
    pub destination: Option<String>,
}

impl OperationSubjects {
    /// 項目数を数えつつ上限で切る。
    pub fn new(items: impl IntoIterator<Item = SubjectItem>, destination: Option<&Path>) -> Self {
        let mut kept = Vec::new();
        let mut total = 0usize;
        for item in items {
            total += 1;
            if kept.len() < MAX_SUBJECT_ITEMS {
                kept.push(item);
            }
        }
        Self {
            items: kept,
            total,
            destination: destination.map(|d| d.to_string_lossy().into_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_cap_items_but_keep_the_total() {
        let items = (0..MAX_SUBJECT_ITEMS + 1)
            .map(|i| SubjectItem::of(format!("f{i}"), Path::new(&format!("C:\\d\\f{i}"))));
        let s = OperationSubjects::new(items, None);
        assert_eq!(s.items.len(), MAX_SUBJECT_ITEMS);
        assert_eq!(s.total, MAX_SUBJECT_ITEMS + 1);
    }

    #[test]
    fn subjects_keep_the_destination_text() {
        let s = OperationSubjects::new(
            [SubjectItem::named_by_path(Path::new("C:\\a\\x.txt"))],
            Some(Path::new("D:\\dst")),
        );
        assert_eq!(s.destination.as_deref(), Some("D:\\dst"));
        assert_eq!(s.items[0].name, "x.txt");
        assert_eq!(s.total, 1);
    }
}
