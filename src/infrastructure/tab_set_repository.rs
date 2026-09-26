//! タブセット（#1396）の永続化。exe 隣の `tab_sets.toml` を読み書きする。
//!
//! # なぜ `config.toml` と別ファイルなのか
//!
//! 設定は終了時に**全体を書き戻す**（#1289 / #1290）。タブセットは使うほど数が増える利用者の
//! 資産で、同じファイルに同居させると、設定が 1 度既定へ落ちた保存でタブセットまで巻き添えで
//! 消える。[`tag_repository`](super::tag_repository) と同じ理由で分ける。
//!
//! # なぜキャッシュを持たないか
//!
//! このリポジトリは状態を持たず、操作のたびにファイルを読む。設定の読み込み（インポートに
//! よる置き換え）が別経路で `tab_sets.toml` を差し替えても、次の操作が古いメモリ上の
//! キャッシュを読み返す心配が無い——再読込を明示的に呼ぶ必要が無い。
//!
//! # 壊れていた原本の扱い
//!
//! 書き換える操作（保存・削除）は必ず [`TabSetRepository::load_for_update`] で読み直してから
//! 書く。**判断は書く直前に毎回行う**（起動時に 1 回だけ決めて覚えておかない）:
//!
//! - TOML として解釈できない原本は `tab_sets.toml.invalid` へ**複製**してから書き直す
//!   （[`TagRepository`](super::tag_repository::TagRepository) と同じ）。複製できなければ書かない。
//! - **読めなかった**（共有違反・ACL 等の I/O エラー）ときは書かない。同期フォルダーや
//!   ウイルス対策が一瞬掴んでいるだけのことがあり、ここで空の一覧から書き直すと他のタブセットが
//!   消える。次の操作でもう一度読みに行けばよいので、禁止を覚えておく必要も無い。
//!
//! # ファイル形式
//!
//! ```toml
//! version = 1
//!
//! [[sets]]
//! name = "作業用"
//! dual = true
//! active_pane = 0
//!
//! [[sets.panes]]
//! tabs = ["file:///C:/work", "file:///C:/work/reports"]
//! active = 0
//! locked = [1]
//!
//! [[sets.panes]]
//! tabs = ["file:///C:/tmp"]
//! active = 0
//! ```
//!
//! タブのパスは `VirtualPath::to_canonical_url()` の文字列。この層では解釈しない。

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// `tab_sets.toml` のスキーマ版。読み込み側は将来の移行のために記録するだけで、現状は 1 のみ。
const CURRENT_TAB_SETS_VERSION: u32 = 1;

/// 読み込みに失敗した理由。呼び出し側が「原本を退避すべきか」を判断するために返す。
///
/// **ファイルが無いのは失敗ではない**（初回起動の正常系）ので、この型にはならない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabSetLoadFailure {
    /// ファイルは在るが読めなかった（ACL・I/O エラー）。
    Read,
    /// TOML として解釈できなかった。
    Parse,
}

/// タブセット 1 件。
///
/// `#[serde(default)]` をコンテナに付けるのは [`TabSetFile`] と同じ理由——手で編集された
/// ファイルで 1 項目欠けただけで、ファイル全体が読めなくなるのを避ける。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSet {
    pub name: String,
    pub dual: bool,
    pub active_pane: usize,
    pub panes: Vec<TabSetPane>,
}

/// タブセットが持つペイン 1 つ分。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSetPane {
    pub tabs: Vec<String>,
    pub active: usize,
    /// ロック中タブの索引（#1395）。空なら TOML に `locked` キー自体を出さない
    /// （ロックを使っていない大多数のペインでファイルを膨らませないため）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locked: Vec<usize>,
}

/// `tab_sets.toml` の読み書き。
pub struct TabSetRepository {
    file_path: PathBuf,
}

impl TabSetRepository {
    /// 保存先のパスを指定して作る。
    pub fn new(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: file_path.as_ref().to_path_buf(),
        }
    }

    /// 読み込む。失敗しても起動は妨げず、空の一覧で続行する（失敗内容は併せて返す）。
    ///
    /// 失敗でないのは**ファイルが無いときだけ**。判定に `Path::exists()` を使わないのは
    /// [`TagRepository::load`](super::tag_repository::TagRepository::load) と同じ理由で、
    /// metadata の取得失敗まで「無い」に潰れ、退避されないまま上書きされるため。
    pub fn load(&self) -> (Vec<TabSet>, Option<TabSetLoadFailure>) {
        let content = match fs::read_to_string(&self.file_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (Vec::new(), None);
            }
            Err(e) => {
                log::warn!("Failed to read tab sets file, starting with none: {e:?}");
                return (Vec::new(), Some(TabSetLoadFailure::Read));
            }
        };
        match toml::from_str::<TabSetFile>(&content) {
            Ok(file) => (file.sets, None),
            Err(e) => {
                log::warn!("Failed to parse tab sets TOML, starting with none: {e:?}");
                (Vec::new(), Some(TabSetLoadFailure::Parse))
            }
        }
    }

    /// 書き換える前に読む。返した一覧を変更して [`save`](Self::save) へ渡す。
    ///
    /// `Err` のときは**書いてはいけない**（モジュール doc「壊れていた原本の扱い」）:
    ///
    /// - [`TabSetLoadFailure::Read`] — 読めなかった。原本には触らない。
    /// - [`TabSetLoadFailure::Parse`] — 解釈できず、`.invalid` への複製にも失敗した。
    ///
    /// 解釈できなかったが複製できたときは空の一覧を返す（原本は `.invalid` に残っている）。
    pub fn load_for_update(&self) -> Result<Vec<TabSet>, TabSetLoadFailure> {
        match self.load() {
            (sets, None) => Ok(sets),
            (_, Some(TabSetLoadFailure::Read)) => Err(TabSetLoadFailure::Read),
            (_, Some(TabSetLoadFailure::Parse)) => self
                .preserve_unparsable()
                .map(|_| Vec::new())
                .ok_or(TabSetLoadFailure::Parse),
        }
    }

    /// 書き込む。書き換える操作は [`load_for_update`](Self::load_for_update) が `Ok` を返した
    /// ときだけここへ来ること。
    ///
    /// 既存ファイルを直接 truncate して書き直さず、同じディレクトリの一時ファイルへ**書き切って
    /// `sync_all` まで済ませてから**置き換える（[`TagRepository::save`](super::tag_repository::TagRepository::save)
    /// と同じ手順・同じ理由）。
    pub fn save(&self, sets: &[TabSet]) -> Result<(), Box<dyn std::error::Error>> {
        let file = TabSetFile {
            version: CURRENT_TAB_SETS_VERSION,
            sets: sets.to_vec(),
        };
        let content = toml::to_string(&file)?;
        let dir = self.file_path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(content.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.file_path).map_err(|e| e.error)?;
        Ok(())
    }

    /// 解釈できなかった `tab_sets.toml` を `tab_sets.toml.invalid` へ複製し、その保存先を返す。
    /// 失敗したら `None`。`rename` ではなく `copy` なのは、退避に失敗しても原本をその場に
    /// 残すため。
    fn preserve_unparsable(&self) -> Option<PathBuf> {
        let mut name = self.file_path.clone().into_os_string();
        name.push(".invalid");
        let backup = PathBuf::from(name);
        match fs::copy(&self.file_path, &backup) {
            Ok(_) => {
                log::warn!(
                    "Preserved unreadable tab sets file as {} before it gets overwritten",
                    backup.display()
                );
                Some(backup)
            }
            Err(e) => {
                log::error!(
                    "Failed to preserve unreadable tab sets file to {}: {e:?}. Not overwriting it",
                    backup.display()
                );
                None
            }
        }
    }
}

/// 名前の完全一致で既存を**同じ位置で**置き換え、無ければ末尾に追加する。
///
/// 位置を保つのは、一覧（メニュー・ダイアログ）の並びが上書き保存のたびに変わらないため。
pub fn upsert(sets: &mut Vec<TabSet>, set: TabSet) {
    if let Some(existing) = sets.iter_mut().find(|s| s.name == set.name) {
        *existing = set;
    } else {
        sets.push(set);
    }
}

/// 名前が一致した 1 件を削除する。削除できたら `true`。
pub fn remove(sets: &mut Vec<TabSet>, name: &str) -> bool {
    let before = sets.len();
    sets.retain(|s| s.name != name);
    sets.len() != before
}

/// 名前が一致するタブセットを探す。
pub fn find<'a>(sets: &'a [TabSet], name: &str) -> Option<&'a TabSet> {
    sets.iter().find(|s| s.name == name)
}

// ─── ファイル表現（serde）────────────────────────────────────────────────────

/// `tab_sets.toml` 全体。`#[serde(default)]` は**コンテナ側**に付ける（#1289）。
/// フィールド単位にすると、1 項目欠けただけでファイル全体が既定へ落ちる。
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct TabSetFile {
    version: u32,
    sets: Vec<TabSet>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo() -> (tempfile::TempDir, TabSetRepository) {
        let dir = tempfile::tempdir().expect("一時ディレクトリを作れるはず");
        let repo = TabSetRepository::new(dir.path().join("tab_sets.toml"));
        (dir, repo)
    }

    fn sample() -> Vec<TabSet> {
        vec![TabSet {
            name: "作業用".to_string(),
            dual: true,
            active_pane: 1,
            panes: vec![
                TabSetPane {
                    tabs: vec![
                        "file:///C:/work".to_string(),
                        "file:///C:/work/reports".to_string(),
                    ],
                    active: 1,
                    locked: vec![0],
                },
                TabSetPane {
                    tabs: vec!["file:///C:/tmp".to_string()],
                    active: 0,
                    locked: Vec::new(),
                },
            ],
        }]
    }

    /// タブ・ロック・active・active_pane の全フィールドが save → load で完全一致する。
    /// どれか 1 つ落ちると、保存して開き直しただけでタブセットの内容が変わる。
    #[test]
    fn round_trip_preserves_tabs_locks_active_and_dual() {
        let (_dir, repo) = temp_repo();
        let original = sample();
        repo.save(&original).expect("保存できるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded, original);
    }

    /// ファイルが無いのは初回起動の正常系。失敗として扱うと、起動のたびに空の
    /// `tab_sets.toml.invalid` が作られる。
    #[test]
    fn missing_file_is_empty_not_failure() {
        let (_dir, repo) = temp_repo();
        let (loaded, failure) = repo.load();
        assert!(loaded.is_empty());
        assert_eq!(failure, None);
    }

    /// 解釈できない原本は `.invalid` へ複製してから、空の一覧として書き換えを許す。
    #[test]
    fn unparsable_file_is_preserved_before_update() {
        let (dir, repo) = temp_repo();
        let path = dir.path().join("tab_sets.toml");
        fs::write(&path, "this is not toml [[[").expect("書けるはず");

        assert_eq!(repo.load().1, Some(TabSetLoadFailure::Parse));
        let sets = repo
            .load_for_update()
            .expect("退避できたので書き換えてよい");
        assert!(sets.is_empty());

        let backup = dir.path().join("tab_sets.toml.invalid");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "this is not toml [[[");
        assert!(path.exists(), "原本もその場に残る（rename ではなく copy）");
    }

    /// 複製できなければ書き換えを許さない。許すと、空の一覧が唯一残っている原本を消す。
    #[test]
    fn update_is_refused_when_the_broken_original_cannot_be_preserved() {
        let (dir, repo) = temp_repo();
        fs::write(dir.path().join("tab_sets.toml"), "not toml [[[").expect("書けるはず");
        // 退避先をディレクトリにしておくと `fs::copy` が失敗する。
        fs::create_dir(dir.path().join("tab_sets.toml.invalid")).expect("作れるはず");

        assert_eq!(repo.load_for_update(), Err(TabSetLoadFailure::Parse));
    }

    /// 禁止は覚えない: 退避先の障害が取り除かれれば、次の書き換えは通る（起動し直さなくてよい）。
    #[test]
    fn a_refused_update_does_not_stick() {
        let (dir, repo) = temp_repo();
        fs::write(dir.path().join("tab_sets.toml"), "not toml [[[").expect("書けるはず");
        let blocker = dir.path().join("tab_sets.toml.invalid");
        fs::create_dir(&blocker).expect("作れるはず");
        assert!(repo.load_for_update().is_err());

        fs::remove_dir(&blocker).expect("消せるはず");
        assert_eq!(repo.load_for_update(), Ok(Vec::new()));
    }

    /// **読めなかった**（I/O エラー）ときは書き換えを許さず、原本にも `.invalid` にも触らない。
    /// 同期フォルダー等が一瞬掴んでいるだけでも、空の一覧から書き直すと他のタブセットが消える。
    #[test]
    fn unreadable_file_refuses_update_without_touching_it() {
        let (dir, repo) = temp_repo();
        // パスをディレクトリにすると `read_to_string` が NotFound 以外で失敗する。
        fs::create_dir(dir.path().join("tab_sets.toml")).expect("作れるはず");

        assert_eq!(repo.load().1, Some(TabSetLoadFailure::Read));
        assert_eq!(repo.load_for_update(), Err(TabSetLoadFailure::Read));
        assert!(!dir.path().join("tab_sets.toml.invalid").exists());
    }

    /// 名前が一致する 2 件目を upsert すると、件数を変えずその位置で内容が置き換わる。
    /// 新しい名前なら末尾に追加される。
    #[test]
    fn upsert_same_name_replaces_in_place() {
        let mut sets = vec![
            TabSet {
                name: "a".to_string(),
                dual: false,
                active_pane: 0,
                panes: vec![],
            },
            TabSet {
                name: "b".to_string(),
                dual: false,
                active_pane: 0,
                panes: vec![],
            },
            TabSet {
                name: "c".to_string(),
                dual: false,
                active_pane: 0,
                panes: vec![],
            },
        ];

        upsert(
            &mut sets,
            TabSet {
                name: "b".to_string(),
                dual: true,
                active_pane: 2,
                panes: vec![],
            },
        );
        assert_eq!(sets.len(), 3);
        assert_eq!(sets[1].name, "b");
        assert!(sets[1].dual);
        assert_eq!(sets[1].active_pane, 2);

        upsert(
            &mut sets,
            TabSet {
                name: "d".to_string(),
                dual: false,
                active_pane: 0,
                panes: vec![],
            },
        );
        assert_eq!(sets.len(), 4);
        assert_eq!(sets[3].name, "d");
    }

    /// 名前が一致した 1 件だけ消える。無い名前は何もせず `false`。
    #[test]
    fn remove_by_name() {
        let mut sets = sample();
        sets.push(TabSet {
            name: "別".to_string(),
            dual: false,
            active_pane: 0,
            panes: vec![],
        });

        assert!(!remove(&mut sets, "無い名前"));
        assert_eq!(sets.len(), 2);

        assert!(remove(&mut sets, "作業用"));
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].name, "別");

        assert_eq!(find(&sets, "別").map(|s| s.name.as_str()), Some("別"));
        assert_eq!(find(&sets, "作業用"), None);
    }

    /// `locked` が空のペインは TOML に `locked` キー自体が出ない。
    /// ロックを使っていない大多数のペインでファイルを膨らませないため。
    #[test]
    fn locked_is_omitted_when_empty() {
        let (dir, repo) = temp_repo();
        repo.save(&sample()).expect("保存できるはず");
        let text = fs::read_to_string(dir.path().join("tab_sets.toml")).unwrap();
        // 2 番目のペイン（locked が空）のブロックだけを見る必要は無い——1 番目は
        // `locked = [0]` を持つので、"locked" という語自体が出ることは確認済み。
        // ここでは空配列の明示 `locked = []` が出ないことを確かめる。
        assert!(
            !text.contains("locked = []"),
            "空の locked は書かれてはいけない: {text}"
        );
        assert!(text.contains("locked"), "非空の locked は書かれる: {text}");
    }
}
