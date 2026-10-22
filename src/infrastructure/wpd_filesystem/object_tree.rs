//! デバイス内パス → WPD オブジェクト ID の解決（#1401）。
//!
//! WPD のオブジェクトは**パスでなく ID で指す**（MTP のオブジェクトハンドル由来の不透明な文字列）。
//! `wpd://端末/内部共有ストレージ/DCIM` の `/内部共有ストレージ/DCIM` を ID へ引くには、
//! ルート（`DEVICE`）から 1 段ずつ子を列挙して名前で照合するしかない。MTP の列挙は 1 段ごとに
//! デバイスとの往復が要るので、引いた結果は [`ObjectIdCache`] に溜めて次から省く。
//!
//! # キャッシュが古くなる経路
//!
//! 端末側でファイルを消した・別アプリが作り直した、などでキャッシュの ID は黙って無効になる。
//! 解決の途中でキャッシュ由来の ID の子を引けなかったら、その接頭辞以下を捨ててルートから
//! **1 回だけ**引き直す（[`ObjectIdCache::resolve`]）。解決し終えた ID そのものが古かった場合は
//! 呼び出し側が [`Resolved::from_cache`] を見て同じ規則で引き直す。
//!
//! # 列挙済みフォルダーでの不在
//!
//! 列挙したフォルダーは子の名前を全部知っているので、そこに無い名前は列挙し直さずに
//! [`AppError::PathNotFound`] を返す。コピーで新しい名前を書くたびに宛先フォルダー（DCIM なら
//! 数千件、1 件ごとにプロパティ取得の往復）を引き直さないため。端末側で増えた項目は、
//! 一覧の再読み込み（`list_dir` は常にキャッシュを使わず列挙し、記録を差し替える）まで見えない。
//! ファイル監視を持たない他の接続型 FS と同じ見え方。
//!
//! COM には触らない（列挙は [`ObjectSource`] 越し）。テストは偽のツリーで回す。

use crate::domain::error::AppError;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::SystemTime;

/// デバイスオブジェクト（ルート）の ID。WPD の `WPD_DEVICE_OBJECT_ID` と同じ値。
pub(crate) const ROOT_ID: &str = "DEVICE";

/// オブジェクトの種別。ストレージ（機能オブジェクト）はフォルダーとして見せる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WpdObjectKind {
    Storage,
    Folder,
    File,
    /// 列挙には載るのに名前が読めないオブジェクト（端末が画面ロック中など）。本当に消えた
    /// ハンドルか、一時的に読めないだけの実在物かは区別できない。一覧には出さず、これを含む
    /// 列挙は「全件分かった」証拠に使わない（[`ObjectIdCache::record_children`]）。
    Unreadable,
}

impl WpdObjectKind {
    /// 子を持ちうる（フォルダーとして降りられる）か。
    pub(crate) fn is_container(self) -> bool {
        matches!(self, Self::Storage | Self::Folder)
    }
}

/// 列挙で得た 1 オブジェクト分のメタデータ。
#[derive(Clone, Debug)]
pub(crate) struct WpdObject {
    pub id: String,
    pub name: String,
    pub kind: WpdObjectKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// 子オブジェクトの列挙元（実装は COM のセッション、テストは偽のツリー）。
pub(crate) trait ObjectSource {
    fn children(&self, parent_id: &str) -> Result<Vec<WpdObject>, AppError>;
}

/// デバイス内パスを区切りで分けた名前の列。`/` と `\` の両方を区切りとして受け、空要素は捨てる
/// （`Path` の表記は呼び出し経路によって `/` 始まりにも `\` 混じりにもなるため）。
pub(crate) fn segments(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// 名前の列からキャッシュのキー（`/a/b`）を作る。ルートは `/`。
fn key_of(segs: &[String]) -> String {
    let mut key = String::from("/");
    key.push_str(&segs.join("/"));
    key
}

/// 解決結果。`from_cache` は、終点の ID をキャッシュから取ったか（＝古い可能性があるか）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub id: String,
    pub from_cache: bool,
}

/// パス → オブジェクト ID のキャッシュ。1 デバイスにつき 1 つ持つ。
#[derive(Default)]
pub(crate) struct ObjectIdCache {
    map: HashMap<String, String>,
    /// 子を全件列挙して記録したフォルダーのキー。
    listed: HashSet<String>,
}

impl ObjectIdCache {
    /// `parent` 直下の列挙結果を記録する（列挙のついでに子の ID を溜める）。前回の列挙に
    /// あって今回無い子は、その配下ごと捨てる。
    ///
    /// 名前の読めない子（[`WpdObjectKind::Unreadable`]）が混じっていたら、その親を「列挙済み」に
    /// しない——読めなかった子が実在していたら、「列挙済みフォルダーに無い名前＝不在」の判定が
    /// 実在物を「無い」と答え、上書きの確認を飛ばして同名の作成へ進んでしまう。
    pub(crate) fn record_children(&mut self, parent: &Path, children: &[WpdObject]) {
        let mut segs = segments(parent);
        let parent_key = key_of(&segs);
        let child_prefix = if parent_key == "/" {
            "/".to_string()
        } else {
            format!("{parent_key}/")
        };
        let readable: Vec<&WpdObject> = children
            .iter()
            .filter(|c| c.kind != WpdObjectKind::Unreadable)
            .collect();
        let present: HashSet<&str> = readable.iter().map(|c| c.name.as_str()).collect();
        let vanished: Vec<String> = self
            .map
            .keys()
            .filter_map(|k| k.strip_prefix(&child_prefix))
            .filter(|rest| !rest.is_empty() && !rest.contains('/') && !present.contains(rest))
            .map(|rest| format!("{child_prefix}{rest}"))
            .collect();
        for key in vanished {
            self.invalidate(Path::new(&key));
        }
        if readable.len() == children.len() {
            self.listed.insert(parent_key);
        } else {
            self.listed.remove(&parent_key);
        }
        for child in readable {
            segs.push(child.name.clone());
            self.map.insert(key_of(&segs), child.id.clone());
            segs.pop();
        }
    }

    /// 記録をすべて捨てる（デバイスを開き直したとき。ID はセッションをまたいで保たれない）。
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.listed.clear();
    }

    /// 1 件を記録する（作成・改名の直後）。
    pub(crate) fn insert(&mut self, path: &Path, id: String) {
        self.map.insert(key_of(&segments(path)), id);
    }

    /// `path` の親を「列挙済み」でなくする（次の解決で親を列挙し直させる）。`path` について
    /// 確かなことが言えなくなったとき（退避を元へ戻せなかった等）に使う。
    pub(crate) fn forget_listing_of_parent(&mut self, path: &Path) {
        let mut segs = segments(path);
        segs.pop();
        self.listed.remove(&key_of(&segs));
    }

    /// `path` とその配下の記録を捨てる（削除・改名・古い ID を踏んだとき）。
    pub(crate) fn invalidate(&mut self, path: &Path) {
        let key = key_of(&segments(path));
        let prefix = format!("{key}/");
        let doomed = |k: &String| key == "/" || k == &key || k.starts_with(&prefix);
        self.map.retain(|k, _| !doomed(k));
        self.listed.retain(|k| !doomed(k));
    }

    /// `path` を ID へ解決する。キャッシュにある最長の接頭辞から先だけを列挙で引く。
    ///
    /// キャッシュ由来の ID の子を引けなかった（古い ID を踏んだ）ときは、その接頭辞以下を捨てて
    /// ルートから 1 回だけ引き直す。名前が無いときは [`AppError::PathNotFound`]。
    pub(crate) fn resolve(
        &mut self,
        source: &dyn ObjectSource,
        path: &Path,
    ) -> Result<Resolved, AppError> {
        let segs = segments(path);
        match self.walk(source, &segs, true) {
            Err(WalkError::StaleCache(prefix_len)) => {
                self.invalidate(Path::new(&key_of(&segs[..prefix_len])));
                self.walk(source, &segs, false).map_err(WalkError::into_app)
            }
            other => other.map_err(WalkError::into_app),
        }
    }

    /// キャッシュを使わずに解決し直す（終点の ID が古かったときの引き直し用）。
    pub(crate) fn resolve_fresh(
        &mut self,
        source: &dyn ObjectSource,
        path: &Path,
    ) -> Result<Resolved, AppError> {
        self.invalidate(path);
        let segs = segments(path);
        self.walk(source, &segs, false).map_err(WalkError::into_app)
    }

    fn walk(
        &mut self,
        source: &dyn ObjectSource,
        segs: &[String],
        use_cache: bool,
    ) -> Result<Resolved, WalkError> {
        if segs.is_empty() {
            return Ok(Resolved {
                id: ROOT_ID.to_string(),
                from_cache: false,
            });
        }
        // キャッシュにある最長の接頭辞を探す（全体が当たればそのまま返す）。
        let mut start = 0usize;
        let mut current = ROOT_ID.to_string();
        if use_cache {
            for len in (1..=segs.len()).rev() {
                if let Some(id) = self.map.get(&key_of(&segs[..len])) {
                    if len == segs.len() {
                        return Ok(Resolved {
                            id: id.clone(),
                            from_cache: true,
                        });
                    }
                    start = len;
                    current = id.clone();
                    break;
                }
            }
        }
        // 列挙済みのフォルダーに名前が無い（最長一致がそこで止まった）＝不在。
        if use_cache && self.listed.contains(&key_of(&segs[..start])) {
            return Err(WalkError::App(AppError::PathNotFound(key_of(segs))));
        }
        for depth in start..segs.len() {
            let children = match source.children(&current) {
                Ok(children) => children,
                // キャッシュ由来の ID の子を引けなかった＝古い ID の疑い。
                Err(_) if depth == start && start > 0 => {
                    return Err(WalkError::StaleCache(start));
                }
                Err(e) => return Err(WalkError::App(e)),
            };
            let parent_key = key_of(&segs[..depth]);
            self.record_children(Path::new(&parent_key), &children);
            let Some(next) = children
                .iter()
                .find(|c| c.kind != WpdObjectKind::Unreadable && c.name == segs[depth])
            else {
                // 名前の読めない子が残っていたら、それが探している名前かもしれない。「無い」と
                // 断定すると `try_exists` が実在物を不在と答え、上書きの確認を飛ばして新規作成へ
                // 進む（PR #2753 のレビュー）。判定不能の入出力エラーにする。
                if children.iter().any(|c| c.kind == WpdObjectKind::Unreadable) {
                    return Err(WalkError::App(AppError::Io(std::io::Error::other(
                        format!(
                            "WPD: cannot confirm whether {} exists; some items under {} cannot be read",
                            key_of(segs),
                            key_of(&segs[..depth])
                        ),
                    ))));
                }
                return Err(WalkError::App(AppError::PathNotFound(key_of(segs))));
            };
            if depth + 1 < segs.len() && !next.kind.is_container() {
                return Err(WalkError::App(AppError::PathNotFound(key_of(segs))));
            }
            current = next.id.clone();
        }
        Ok(Resolved {
            id: current,
            from_cache: false,
        })
    }
}

enum WalkError {
    /// 先頭 `n` 要素ぶんのキャッシュ由来 ID が使えなかった。
    StaleCache(usize),
    App(AppError),
}

impl WalkError {
    fn into_app(self) -> AppError {
        match self {
            // 引き直しでもキャッシュを使わないので通常ここへは来ない。来たら不在として扱う。
            Self::StaleCache(_) => AppError::PathNotFound(String::new()),
            Self::App(e) => e,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// 偽のオブジェクトツリー。`children` の呼び出し回数を数える。
    struct FakeTree {
        nodes: RefCell<HashMap<String, Vec<WpdObject>>>,
        calls: RefCell<Vec<String>>,
    }

    fn obj(id: &str, name: &str, kind: WpdObjectKind) -> WpdObject {
        WpdObject {
            id: id.to_string(),
            name: name.to_string(),
            kind,
            size: 0,
            modified: None,
        }
    }

    impl FakeTree {
        /// DEVICE → s1「内部共有ストレージ」→ f1「DCIM」→ f2「Camera」→ p1「a.jpg」
        fn sample() -> Self {
            let mut nodes = HashMap::new();
            nodes.insert(
                ROOT_ID.to_string(),
                vec![obj("s1", "内部共有ストレージ", WpdObjectKind::Storage)],
            );
            nodes.insert(
                "s1".to_string(),
                vec![
                    obj("f1", "DCIM", WpdObjectKind::Folder),
                    obj("x1", "memo.txt", WpdObjectKind::File),
                ],
            );
            nodes.insert(
                "f1".to_string(),
                vec![obj("f2", "Camera", WpdObjectKind::Folder)],
            );
            nodes.insert(
                "f2".to_string(),
                vec![obj("p1", "a.jpg", WpdObjectKind::File)],
            );
            Self {
                nodes: RefCell::new(nodes),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl ObjectSource for FakeTree {
        fn children(&self, parent_id: &str) -> Result<Vec<WpdObject>, AppError> {
            self.calls.borrow_mut().push(parent_id.to_string());
            self.nodes
                .borrow()
                .get(parent_id)
                .cloned()
                .ok_or_else(|| AppError::PathNotFound(parent_id.to_string()))
        }
    }

    /// 名前を 1 段ずつ照合して ID に届く。日本語名も素通しで比べる。
    #[test]
    fn resolves_by_name_from_root() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let got = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg"))
            .unwrap();
        assert_eq!(
            got,
            Resolved {
                id: "p1".into(),
                from_cache: false
            }
        );
    }

    /// ルートはデバイスオブジェクトそのもの（列挙しない）。
    #[test]
    fn root_is_device_object() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        assert_eq!(cache.resolve(&tree, Path::new("/")).unwrap().id, ROOT_ID);
        assert!(tree.calls.borrow().is_empty());
    }

    /// 2 回目は列挙せずにキャッシュから返し、古い可能性を `from_cache` で知らせる。
    #[test]
    fn second_resolve_uses_cache() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let path = Path::new("/内部共有ストレージ/DCIM");
        cache.resolve(&tree, path).unwrap();
        let before = tree.calls.borrow().len();
        let got = cache.resolve(&tree, path).unwrap();
        assert_eq!(tree.calls.borrow().len(), before);
        assert!(got.from_cache);
        assert_eq!(got.id, "f1");
    }

    /// 途中のキャッシュ ID が古い（端末側で作り直された）とき、ルートから 1 回だけ引き直す。
    #[test]
    fn stale_prefix_is_refetched_once() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM"))
            .unwrap();
        // 端末側で DCIM が f1 → f9 に作り直された。
        {
            let mut nodes = tree.nodes.borrow_mut();
            let camera = nodes.remove("f1").unwrap();
            nodes.insert("f9".into(), camera);
            nodes.insert("s1".into(), vec![obj("f9", "DCIM", WpdObjectKind::Folder)]);
        }
        tree.calls.borrow_mut().clear();
        let got = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera"))
            .unwrap();
        assert_eq!(got.id, "f2");
        // f1（古い）で 1 回失敗し、ルートから DEVICE → s1 → f9 と引き直す。
        assert_eq!(
            *tree.calls.borrow(),
            vec!["f1", ROOT_ID, "s1", "f9"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
    }

    /// 無い名前は `PathNotFound`（`try_exists` が「無い」と表明できる種別）。
    #[test]
    fn missing_name_is_path_not_found() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/Music"))
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// ファイルの下へは降りない（同名のフォルダーが無い限り不在）。
    #[test]
    fn cannot_descend_into_file() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/memo.txt/x"))
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// 捨てるのは指定パスとその配下だけで、兄弟や親は残る。
    #[test]
    fn invalidate_drops_subtree_only() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg"))
            .unwrap();
        cache.invalidate(Path::new("/内部共有ストレージ/DCIM"));
        assert!(!cache.map.contains_key("/内部共有ストレージ/DCIM"));
        assert!(
            !cache
                .map
                .contains_key("/内部共有ストレージ/DCIM/Camera/a.jpg")
        );
        assert!(cache.map.contains_key("/内部共有ストレージ/memo.txt"));
        assert!(cache.map.contains_key("/内部共有ストレージ"));
    }

    /// 列挙済みのフォルダーに無い名前は、列挙し直さずに不在と答える（コピーの宛先判定が
    /// 1 件ごとに大きなフォルダーを引き直さない）。
    #[test]
    fn listed_folder_answers_absence_without_enumeration() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let dcim = Path::new("/内部共有ストレージ/DCIM");
        let id = cache.resolve(&tree, dcim).unwrap().id;
        let children = tree.children(&id).unwrap();
        cache.record_children(dcim, &children);
        tree.calls.borrow_mut().clear();
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/new.jpg"))
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        assert!(tree.calls.borrow().is_empty(), "{:?}", tree.calls.borrow());
    }

    /// 列挙し直して消えていた子は、配下の記録ごと捨てる（古い ID を返さない）。
    #[test]
    fn relisting_drops_vanished_children() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg"))
            .unwrap();
        // 端末側で DCIM が消えた。ストレージを列挙し直す。
        cache.record_children(
            Path::new("/内部共有ストレージ"),
            &[obj("x1", "memo.txt", WpdObjectKind::File)],
        );
        assert!(!cache.map.contains_key("/内部共有ストレージ/DCIM"));
        assert!(
            !cache
                .map
                .contains_key("/内部共有ストレージ/DCIM/Camera/a.jpg")
        );
        assert!(!cache.listed.contains("/内部共有ストレージ/DCIM/Camera"));
        assert!(cache.map.contains_key("/内部共有ストレージ/memo.txt"));
    }

    /// 名前の読めない子が混じった列挙では、その親を「列挙済み」にしない（読めなかった子が
    /// 実在するかもしれないので、無い名前を「不在」と断定しない）。
    #[test]
    fn unreadable_child_keeps_parent_unlisted() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let dcim = Path::new("/内部共有ストレージ/DCIM");
        cache.resolve(&tree, dcim).unwrap();
        cache.record_children(
            dcim,
            &[
                obj("f2", "Camera", WpdObjectKind::Folder),
                obj("oB44", "oB44", WpdObjectKind::Unreadable),
            ],
        );
        assert!(!cache.listed.contains("/内部共有ストレージ/DCIM"));
        assert!(!cache.map.contains_key("/内部共有ストレージ/DCIM/oB44"));
        tree.calls.borrow_mut().clear();
        // 列挙済みでないので、無い名前は列挙し直して確かめる。
        let _ = cache.resolve(&tree, Path::new("/内部共有ストレージ/DCIM/new.jpg"));
        assert!(!tree.calls.borrow().is_empty());
    }

    /// 名前が見つからなくても、読めない子が残る列挙では「無い」と断定しない（判定不能の
    /// 入出力エラー）。`PathNotFound` を返すと `try_exists` が実在物を不在と答える。
    #[test]
    fn unreadable_sibling_makes_absence_undecidable() {
        let tree = FakeTree::sample();
        tree.nodes.borrow_mut().insert(
            "f1".into(),
            vec![
                obj("f2", "Camera", WpdObjectKind::Folder),
                obj("oB44", "oB44", WpdObjectKind::Unreadable),
            ],
        );
        let mut cache = ObjectIdCache::default();
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/a.jpg"))
            .unwrap_err();
        assert!(matches!(err, AppError::Io(_)), "{err:?}");
        // 読める名前はそのまま解決できる。
        assert_eq!(
            cache
                .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera"))
                .unwrap()
                .id,
            "f2"
        );
    }

    /// `/` と `\` のどちらの表記でも同じキーに当たる。
    #[test]
    fn separators_are_interchangeable() {
        assert_eq!(
            segments(Path::new("\\内部共有ストレージ\\DCIM")),
            segments(Path::new("/内部共有ストレージ/DCIM/"))
        );
    }
}
