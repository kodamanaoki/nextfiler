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

    /// 実績（`TransferUndoInfo::items` の `(元, 着地)`）で行き先を確かめ直す。
    ///
    /// **計画値のままにしない。** 宣言はジョブを走らせる前の値で、改名の衝突回避（シェルが
    /// `b (2).txt` へ着地させる、#2353）やコピーの「両方残す」では、実際の着地が計画と違う。
    /// 計画値を記録すると、「消えたファイルの行方」を引く画面が**別の既存ファイル**を指す。
    ///
    /// 照合は元のパスの完全一致だけで行う（推定しない）。左が項目のどれとも一致しない実績
    /// （作成系の `(親, 作ったもの)`、降下した配下の項目など）は触らない。
    pub fn apply_landed(&mut self, landed: &[(std::path::PathBuf, std::path::PathBuf)]) {
        if landed.is_empty() {
            return;
        }
        let by_source: std::collections::HashMap<String, &std::path::PathBuf> = landed
            .iter()
            .rev()
            .map(|(from, to)| (from.to_string_lossy().into_owned(), to))
            .collect();
        for item in &mut self.items {
            if let Some(to) = by_source.get(&item.path)
                && to.to_string_lossy() != item.path
            {
                item.to = Some(to.to_string_lossy().into_owned());
            }
        }
    }
}

/// 記録された操作の由来。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogOrigin {
    Forward,
    Undo,
    Redo,
}

/// 記録された操作の結末。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogOutcome {
    Succeeded,
    Incomplete,
    Failed,
    Cancelled,
}

/// 永続操作ログの 1 件。`operation_log.jsonl` の 1 行になる。
///
/// chrono には serde 機能を入れていないので、時刻は文字列で持つ。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OperationLogEntry {
    /// 完了時刻。RFC 3339（ローカルのオフセット付き。`chrono::Local::now().to_rfc3339()`）。
    pub at: String,
    /// 種別（記録時のロケールで凍った名詞。「コピー」など）。
    pub operation: String,
    pub origin: LogOrigin,
    pub outcome: LogOutcome,
    /// 対象の要約（ラベル由来）。無ければ空。
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub items: Vec<SubjectItem>,
    /// 切り詰め前の項目数。
    #[serde(default)]
    pub total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// エラー本文と運ばれなかった項目（CRLF 区切り）。無ければ空。
    #[serde(default)]
    pub detail: String,
}

impl OperationLogEntry {
    /// `at` を時刻として読む。解釈できなければ `None`。
    pub fn at_local(&self) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        chrono::DateTime::parse_from_rfc3339(&self.at).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_round_trips_through_json() {
        let mut e = OperationLogEntry {
            at: chrono::Local::now().to_rfc3339(),
            operation: "コピー".into(),
            origin: LogOrigin::Undo,
            outcome: LogOutcome::Incomplete,
            target: "a.txt ほか 1 件".into(),
            items: vec![SubjectItem::named_by_path(Path::new("C:\\a\\a.txt"))],
            total: 2,
            destination: None,
            detail: "x\r\ny".into(),
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(!json.contains("destination"));
        assert!(!json.contains('\n'));
        assert_eq!(serde_json::from_str::<OperationLogEntry>(&json).unwrap(), e);
        assert!(e.at_local().is_some());
        e.destination = Some("D:\\dst".into());
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("destination"));
        assert_eq!(serde_json::from_str::<OperationLogEntry>(&json).unwrap(), e);
    }

    #[test]
    fn subjects_cap_items_but_keep_the_total() {
        let items = (0..MAX_SUBJECT_ITEMS + 1)
            .map(|i| SubjectItem::of(format!("f{i}"), Path::new(&format!("C:\\d\\f{i}"))));
        let s = OperationSubjects::new(items, None);
        assert_eq!(s.items.len(), MAX_SUBJECT_ITEMS);
        assert_eq!(s.total, MAX_SUBJECT_ITEMS + 1);
    }

    /// 改名の着地が計画と違えば、行き先は実績になる。コピーの項目には着地が足される。
    /// 一致しない実績（作成系の `(親, 作ったもの)`）は何も変えない。
    #[test]
    fn landed_paths_replace_the_planned_destination() {
        use std::path::PathBuf;
        let mut s = OperationSubjects::new(
            [
                SubjectItem::renamed(
                    "b.txt",
                    Path::new("C:\\w\\a.txt"),
                    Path::new("C:\\w\\b.txt"),
                ),
                SubjectItem::of("c.txt", Path::new("C:\\w\\c.txt")),
                SubjectItem::of("d.txt", Path::new("C:\\w\\d.txt")),
            ],
            None,
        );
        s.apply_landed(&[
            (
                PathBuf::from("C:\\w\\a.txt"),
                PathBuf::from("C:\\w\\b (2).txt"),
            ),
            (
                PathBuf::from("C:\\w\\c.txt"),
                PathBuf::from("D:\\dst\\c.txt"),
            ),
            (PathBuf::from("C:\\w"), PathBuf::from("C:\\w\\new")),
        ]);
        assert_eq!(s.items[0].to.as_deref(), Some("C:\\w\\b (2).txt"));
        assert_eq!(s.items[1].to.as_deref(), Some("D:\\dst\\c.txt"));
        assert_eq!(s.items[2].to, None);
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
