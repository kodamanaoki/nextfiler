//! ファイルタグ（#641 / #1317）の永続化。exe 隣の `tags.toml` を読み書きする。
//!
//! # なぜ `config.toml` と別ファイルなのか
//!
//! 設定は終了時に**全体を書き戻す**（#1289 / #1290）。付与表は使うほど行数が伸びるので、
//! 同じファイルに同居させると、設定が 1 度既定へ落ちた保存でタグまで巻き添えで消える。
//! 逆にタグ側が壊れても設定は無事でいてほしい。壊れ方の巻き添えを切るためにファイルを分ける。
//!
//! # 壊れていた原本の扱い
//!
//! [`ConfigRepository`](super::config_repository::ConfigRepository) と同じ規約に揃える——
//! 読めなかった原本は `tags.toml.invalid` へ**複製**して残し、退避できなかったときは
//! 以降の保存を止める。空のタグ集合を書き戻して唯一残っている原本を消してしまうと、
//! 手で付けたタグを取り戻す方法が無くなる。
//!
//! # ファイル形式
//!
//! ```toml
//! version = 1
//! next_id = 3
//!
//! [[tags]]
//! id = "t1"
//! name = "作業中"
//! color = "red"
//!
//! [assignments]
//! "file:///C:/work/a.txt" = ["t1"]
//!
//! [[rules]]
//! tag = "t1"
//! condition = "*.bak type:txt"
//! under = "file:///C:/work"
//! enabled = true
//! ```
//!
//! `[[rules]]` は自動付与ルール（#1455）。`condition` は検索のトークン表記そのままで、
//! 解釈は [`TagRule`](crate::application::tag_rule::TagRule) が持つ。
//!
//! `assignments` のキーは `VirtualPath::to_canonical_url()` の文字列。手で書き足した生パスも
//! [`TagManager::load_state`](crate::application::tag_manager::TagManager::load_state) が
//! 正規化して受け取る。

use crate::application::tag_manager::TagSnapshot;
use crate::application::tag_rule::TagRule;
use crate::domain::tag::{Tag, TagColor, TagId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// `tags.toml` のスキーマ版。読み込み側は将来の移行のために記録するだけで、現状は 1 のみ。
const CURRENT_TAGS_VERSION: u32 = 1;

/// 読み込みに失敗した理由。呼び出し側が「原本を退避すべきか」を判断するために返す。
///
/// **ファイルが無いのは失敗ではない**（初回起動の正常系）ので、この型にはならない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagLoadFailure {
    /// ファイルは在るが読めなかった（ACL・I/O エラー）。
    Read,
    /// TOML として解釈できなかった。
    Parse,
}

/// `tags.toml` の読み書き。
pub struct TagRepository {
    file_path: PathBuf,
    /// 読めなかった原本を退避できていない。真のあいだ [`save`](Self::save) は書き込みを拒否する。
    save_blocked: AtomicBool,
}

impl TagRepository {
    /// 保存先のパスを指定して作る。
    ///
    /// `&str` ではなくパスを受けるのは [`ConfigRepository`](super::config_repository::ConfigRepository)
    /// と同じ理由——非 UTF-8 のパスでも取りこぼさないため。
    pub fn new(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: file_path.as_ref().to_path_buf(),
            save_blocked: AtomicBool::new(false),
        }
    }

    /// 読み込む。失敗しても起動は妨げず、空のタグ集合で続行する（失敗内容は併せて返す）。
    ///
    /// 失敗でないのは**ファイルが無いときだけ**。判定に `Path::exists()` を使わないのは
    /// #1290 と同じ理由で、metadata の取得失敗まで「無い」に潰れ、退避されないまま
    /// 上書きされるため。`ErrorKind::NotFound` だけを欠損として扱う。
    pub fn load(&self) -> (TagSnapshot, Option<TagLoadFailure>) {
        let content = match fs::read_to_string(&self.file_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (TagSnapshot::default(), None);
            }
            Err(e) => {
                log::warn!("Failed to read tags file, starting with no tags: {e:?}");
                return (TagSnapshot::default(), Some(TagLoadFailure::Read));
            }
        };
        match toml::from_str::<TagFile>(&content) {
            Ok(file) => (file.into_snapshot(), None),
            Err(e) => {
                log::warn!("Failed to parse tags TOML, starting with no tags: {e:?}");
                (TagSnapshot::default(), Some(TagLoadFailure::Parse))
            }
        }
    }

    /// 書き込む。読めなかった原本を退避できていないあいだは拒否する。
    ///
    /// # 原子的に置き換える
    ///
    /// **既存ファイルを直接 truncate して書き直さない。** このファイルはタグ定義と全付与の
    /// 唯一のコピーで、書き込みはタグを 1 つ付け外しするたびに全体を書き直す形で走る。途中で
    /// 失敗（ディスク枯渇・プロセス終了・電源断）すると、残るのは空か途中まで書けた TOML に
    /// なる——起動時の `.invalid` 退避も、その時点では壊れた内容しか救えない。
    ///
    /// そこで同じディレクトリの一時ファイルへ**書き切って `sync_all` まで済ませてから**
    /// 置き換える。こうすると、どの時点で落ちても旧版か新版のどちらかが必ず残る。同一
    /// ディレクトリに置くのは、別ボリュームだと置き換えがコピーになって原子性が崩れるため。
    pub fn save(&self, snapshot: &TagSnapshot) -> Result<(), Box<dyn std::error::Error>> {
        if self.save_blocked.load(Ordering::Relaxed) {
            return Err(format!(
                "refusing to overwrite {} with an empty tag set: the unreadable original could not be preserved",
                self.file_path.display()
            )
            .into());
        }
        let content = toml::to_string(&TagFile::from_snapshot(snapshot))?;
        let dir = self.file_path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(content.as_bytes())?;
        // メタデータだけ先に置き換わって中身が後追いになる事故を避けるため、置き換え前に
        // ディスクまで送る。
        tmp.as_file().sync_all()?;
        // 宛先が既にあっても置き換わる（Windows では MOVEFILE_REPLACE_EXISTING）。失敗時は
        // 一時ファイルごと戻ってくるので、原本には触れていない。
        tmp.persist(&self.file_path).map_err(|e| e.error)?;
        Ok(())
    }

    /// 読めなかった `tags.toml` を `tags.toml.invalid` へ退避し、その保存先を返す。
    ///
    /// 引数は [`load`](Self::load) が返した失敗で、`None`（読めた／ファイルが無い）なら
    /// 何もしない。判定を呼び出し側へ置くと、正常なファイルまで起動のたびに複製しかねない。
    ///
    /// `rename` ではなく `copy` なのは、退避に失敗しても原本をその場に残すため。
    /// 退避できなかったときは以降の [`save`](Self::save) を止める——原本を残しても直後の
    /// 保存が上書きすれば同じことで、「残す」という契約が守れない。
    pub fn preserve_if_unreadable(&self, failure: Option<TagLoadFailure>) -> Option<PathBuf> {
        failure?;
        let mut name = self.file_path.clone().into_os_string();
        name.push(".invalid");
        let backup = PathBuf::from(name);
        match fs::copy(&self.file_path, &backup) {
            Ok(_) => {
                log::warn!(
                    "Preserved unreadable tags file as {} before it gets overwritten",
                    backup.display()
                );
                Some(backup)
            }
            Err(e) => {
                self.save_blocked.store(true, Ordering::Relaxed);
                log::error!(
                    "Failed to preserve unreadable tags file to {}: {e:?}. Tag saving is disabled for this session to keep the original intact",
                    backup.display()
                );
                None
            }
        }
    }
}

// ─── ファイル表現（serde）────────────────────────────────────────────────────

/// `tags.toml` 全体。`#[serde(default)]` は**コンテナ側**に付ける（#1289）。
/// フィールド単位にすると、1 項目欠けただけでファイル全体が既定へ落ちる。
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct TagFile {
    version: u32,
    /// 次に採番する ID の番号。削除した番号を再利用しないために保存する。
    next_id: u32,
    tags: Vec<TagEntry>,
    /// アイテムの正規 URL → 付与タグ ID。
    assignments: HashMap<String, Vec<String>>,
    /// 自動付与ルール（#1455）。定義順に評価する。
    rules: Vec<RuleEntry>,
}

#[derive(Serialize, Deserialize, Debug)]
struct TagEntry {
    id: String,
    name: String,
    /// 色の保存文字列（[`TagColor::as_str`]）。
    color: String,
}

/// 自動付与ルール 1 件（#1455）。
///
/// 条件は**検索のトークン表記そのまま**（`*.bak type:txt`）で持つ。解釈済みの構造を
/// 展開して書くと、`SearchQuery` に条件が 1 つ増えるたびにこのファイル形式も変わる——
/// トークン表記は往復変換が保証されている（`to_omnibar_text` / `parse_omnibar_text`）ので、
/// 1 つの文字列で足りる。人が `tags.toml` を開いたときに読めるのも同じ形である。
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct RuleEntry {
    /// 配るタグの ID。
    tag: String,
    /// 条件のトークン表記。
    condition: String,
    /// 場所の限定（正規 URL）。空なら場所で絞らない。
    under: String,
    /// 有効か。**未設定（`None`）は有効**——手で書き足したルールが黙って効かないほうが
    /// 分かりにくい。
    enabled: Option<bool>,
}

impl TagFile {
    fn from_snapshot(snapshot: &TagSnapshot) -> Self {
        Self {
            version: CURRENT_TAGS_VERSION,
            next_id: snapshot.next_id,
            tags: snapshot
                .tags
                .iter()
                .map(|t| TagEntry {
                    id: t.id.as_str().to_string(),
                    name: t.name.clone(),
                    color: t.color.as_str().to_string(),
                })
                .collect(),
            assignments: snapshot
                .assignments
                .iter()
                .map(|(key, ids)| {
                    (
                        key.clone(),
                        ids.iter().map(|i| i.as_str().to_string()).collect(),
                    )
                })
                .collect(),
            rules: snapshot
                .rules
                .iter()
                .map(|r| RuleEntry {
                    tag: r.tag.as_str().to_string(),
                    condition: r.condition_text(),
                    under: r.under.clone().unwrap_or_default(),
                    enabled: Some(r.enabled),
                })
                .collect(),
        }
    }

    fn into_snapshot(self) -> TagSnapshot {
        TagSnapshot {
            tags: self
                .tags
                .into_iter()
                .map(|e| Tag {
                    id: TagId::new(e.id),
                    name: e.name,
                    // 読めない色でもタグ自体は捨てない。捨てると、そのタグの付与が
                    // `load_state` の「定義に無い ID」として道連れに消える——色の綴りを
                    // 1 文字間違えただけで付与が失われるのは割に合わない。
                    color: TagColor::parse(&e.color).unwrap_or_else(|| {
                        log::warn!("Unknown tag color {:?}, falling back to gray", e.color);
                        TagColor::Gray
                    }),
                    // `tags.toml` には一時タグを書かない（`TagManager::snapshot` が除く）ので、
                    // ここで読み込むものはすべて通常タグ。
                    temporary: false,
                })
                .collect(),
            assignments: self
                .assignments
                .into_iter()
                .map(|(key, ids)| (key, ids.into_iter().map(TagId::new).collect()))
                .collect(),
            next_id: self.next_id,
            rules: self
                .rules
                .into_iter()
                // タグを指していないルールは何も配れないので捨てる。手編集で `tag` を
                // 書き忘れた行が、条件だけ持ったまま残るのを防ぐ。
                .filter(|r| !r.tag.trim().is_empty())
                .map(|r| {
                    TagRule::new(
                        TagId::new(r.tag),
                        &r.condition,
                        &r.under,
                        r.enabled.unwrap_or(true),
                    )
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::tag_manager::TagManager;

    fn temp_repo() -> (tempfile::TempDir, TagRepository) {
        let dir = tempfile::tempdir().expect("一時ディレクトリを作れるはず");
        let repo = TagRepository::new(dir.path().join("tags.toml"));
        (dir, repo)
    }

    fn sample() -> TagSnapshot {
        let mgr = TagManager::new();
        let red = mgr.create("作業中", TagColor::Red).id;
        let blue = mgr.create("あとで読む", TagColor::Blue).id;
        // 空白・非 ASCII・`.` を含むキー（TOML のキー引用が要る形）を意図して混ぜる。
        crate::domain::tag::TagStore::assign(&mgr, "file:///C:/work/報告%20書.txt", &red);
        crate::domain::tag::TagStore::assign(&mgr, "file:///C:/work/報告%20書.txt", &blue);
        crate::domain::tag::TagStore::assign(&mgr, "gdrive://abc123", &blue);
        mgr.snapshot()
    }

    #[test]
    fn saved_tags_round_trip() {
        let (_dir, repo) = temp_repo();
        let original = sample();
        repo.save(&original).expect("保存できるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        // `TagManager` を通さない生の読み出しで一致すること（正規化に助けられていない）。
        assert_eq!(loaded, original);
    }

    /// 一時タグ（#1769）は `TagManager::snapshot` の時点で既に落ちているはずだが、実際に
    /// save → load を往復させても復活しないことを固定する。
    #[test]
    fn temporary_tag_is_absent_after_save_and_load() {
        let (_dir, repo) = temp_repo();
        let mgr = TagManager::new();
        let temp = mgr
            .create_temporary(&["file:///C:/work/a.txt".to_string()])
            .unwrap();
        repo.save(&mgr.snapshot()).expect("保存できるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert!(loaded.tags.iter().all(|t| t.id != temp.id));
        assert!(
            loaded
                .assignments
                .values()
                .all(|ids| !ids.contains(&temp.id))
        );
    }

    /// ファイルが無いのは初回起動の正常系。失敗として扱うと、起動のたびに空の
    /// `tags.toml.invalid` が作られる。
    #[test]
    fn a_missing_file_is_not_a_failure() {
        let (_dir, repo) = temp_repo();
        let (loaded, failure) = repo.load();
        assert_eq!(loaded, TagSnapshot::default());
        assert_eq!(failure, None);
        assert_eq!(repo.preserve_if_unreadable(failure), None);
    }

    /// 壊れたファイルは退避してから空で続行する。退避しないと、次の保存で原本が消える。
    #[test]
    fn a_broken_file_is_preserved_before_it_is_overwritten() {
        let (dir, repo) = temp_repo();
        let path = dir.path().join("tags.toml");
        fs::write(&path, "this is not toml [[[").expect("書けるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(loaded, TagSnapshot::default());
        assert_eq!(failure, Some(TagLoadFailure::Parse));

        let backup = repo
            .preserve_if_unreadable(failure)
            .expect("退避できるはず");
        assert_eq!(backup, dir.path().join("tags.toml.invalid"));
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            "this is not toml [[[",
            "退避は複製なので中身がそのまま残る"
        );
        // 原本もその場に残る（rename ではなく copy）。
        assert!(path.exists());
        // 退避できたので保存は止まらない。
        assert!(repo.save(&TagSnapshot::default()).is_ok());
    }

    /// 退避できなかったら保存を止める。止めないと、空のタグ集合が唯一残っている原本を消す。
    #[test]
    fn saving_is_blocked_when_the_broken_original_cannot_be_preserved() {
        let (dir, repo) = temp_repo();
        fs::write(dir.path().join("tags.toml"), "not toml [[[").expect("書けるはず");
        // 退避先をディレクトリにしておくと `fs::copy` が失敗する。
        fs::create_dir(dir.path().join("tags.toml.invalid")).expect("作れるはず");

        let (_, failure) = repo.load();
        assert_eq!(repo.preserve_if_unreadable(failure), None);

        let err = repo
            .save(&TagSnapshot::default())
            .expect_err("退避できていないので保存は拒否される");
        assert!(err.to_string().contains("refusing to overwrite"));
        // 原本は無傷。
        assert_eq!(
            fs::read_to_string(dir.path().join("tags.toml")).unwrap(),
            "not toml [[["
        );
    }

    /// 未知の色はタグごと捨てずに灰色へ倒す。捨てると、色名を 1 文字間違えただけで
    /// そのタグの付与が `load_state` の「定義に無い ID」として道連れに消える。
    #[test]
    fn an_unknown_color_keeps_the_tag_and_its_assignments() {
        let (dir, repo) = temp_repo();
        fs::write(
            dir.path().join("tags.toml"),
            r#"
version = 1
next_id = 2

[[tags]]
id = "t1"
name = "作業中"
color = "chartreuse"

[assignments]
"file:///C:/a.txt" = ["t1"]
"#,
        )
        .expect("書けるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded.tags.len(), 1);
        assert_eq!(loaded.tags[0].color, TagColor::Gray);

        let mgr = TagManager::new();
        mgr.load_state(loaded);
        assert_eq!(
            crate::domain::tag::TagStore::tags_for(&mgr, "file:///C:/a.txt").len(),
            1
        );
    }

    /// 書かれていないセクション・キーは既定で埋まる（`#[serde(default)]` はコンテナ側, #1289）。
    /// フィールド単位に付けていると、`next_id` を書いていない古いファイルでファイル全体が
    /// 既定へ落ち、**タグが丸ごと消える**。
    #[test]
    fn a_partial_file_keeps_what_it_does_have() {
        let (dir, repo) = temp_repo();
        fs::write(
            dir.path().join("tags.toml"),
            r#"
[[tags]]
id = "t1"
name = "作業中"
color = "red"
"#,
        )
        .expect("書けるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded.tags.len(), 1, "書いてあるタグは残る");
        assert_eq!(loaded.next_id, 0, "未設定は 0 で、load_state が繰り上げる");
        assert!(loaded.assignments.is_empty());
    }

    /// 既存ファイルの上へ**繰り返し**保存できること。
    ///
    /// 置き換えは一時ファイル → rename で行う。Windows の `rename` は宛先が存在すると失敗する
    /// ので、置き換えを許す API を使えていないと **2 回目の保存だけが落ちる**（初回しか走らない
    /// テストではすり抜ける）。付け外しのたびに保存する経路なので、2 回目が本番の常態。
    #[test]
    fn saving_over_an_existing_file_replaces_it() {
        let (dir, repo) = temp_repo();
        let path = dir.path().join("tags.toml");

        repo.save(&TagSnapshot::default()).expect("1 回目");
        let first = fs::read_to_string(&path).unwrap();

        let second_snapshot = sample();
        repo.save(&second_snapshot).expect("2 回目も置き換えられる");
        let second = fs::read_to_string(&path).unwrap();

        assert_ne!(first, second);
        assert_eq!(repo.load().0, second_snapshot);
    }

    /// 保存後にディレクトリへ一時ファイルが残らない（付け外しのたびにゴミが増えない）。
    #[test]
    fn saving_leaves_no_temporary_files_behind() {
        let (dir, repo) = temp_repo();
        for _ in 0..3 {
            repo.save(&sample()).expect("保存できるはず");
        }
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["tags.toml".to_string()], "{names:?}");
    }

    /// 保存したファイルにスキーマ版が入る（将来の移行の手掛かり）。
    #[test]
    fn the_saved_file_records_the_schema_version() {
        let (dir, repo) = temp_repo();
        repo.save(&sample()).expect("保存できるはず");
        let text = fs::read_to_string(dir.path().join("tags.toml")).unwrap();
        assert!(
            text.contains(&format!("version = {CURRENT_TAGS_VERSION}")),
            "{text}"
        );
    }

    // ---- 自動付与ルール（#1455）----

    /// ルールは条件・場所・有効の 3 つとも往復する。どれか 1 つ落ちると、開いて保存した
    /// だけでルールの意味が変わる。
    #[test]
    fn rules_round_trip() {
        let (_dir, repo) = temp_repo();
        let mut snapshot = sample();
        let red = snapshot.tags[0].id.clone();
        let blue = snapshot.tags[1].id.clone();
        snapshot.rules = vec![
            TagRule::new(red.clone(), "*.bak type:txt", r"C:\work", true),
            TagRule::new(blue.clone(), "after:2026-01-01", "", false),
        ];
        repo.save(&snapshot).expect("保存できるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded.rules, snapshot.rules);
    }

    /// 手で書き足したルールに `enabled` が無ければ**有効**として読む。無効側へ倒すと、
    /// 書いたのに何も起きないルールが黙って残る。
    #[test]
    fn a_hand_written_rule_without_enabled_is_active() {
        let (dir, repo) = temp_repo();
        fs::write(
            dir.path().join("tags.toml"),
            concat!(
                "version = 1
next_id = 2

",
                "[[tags]]
id = \"t1\"
name = \"作業中\"
color = \"red\"

",
                "[[rules]]
tag = \"t1\"
condition = \"*.bak\"
",
            ),
        )
        .expect("書けるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert_eq!(loaded.rules.len(), 1);
        assert!(loaded.rules[0].enabled);
        assert_eq!(loaded.rules[0].under, None);
    }

    /// タグを指していない行は捨てる。残すと、配る先の無いルールが一覧に並ぶ。
    #[test]
    fn a_rule_without_a_tag_is_discarded() {
        let (dir, repo) = temp_repo();
        fs::write(
            dir.path().join("tags.toml"),
            concat!(
                "version = 1
next_id = 2

",
                "[[tags]]
id = \"t1\"
name = \"作業中\"
color = \"red\"

",
                "[[rules]]
condition = \"*.bak\"
",
            ),
        )
        .expect("書けるはず");

        assert!(repo.load().0.rules.is_empty());
    }

    /// ルールを持たない既存の `tags.toml`（#1455 より前に書かれたもの）もそのまま読める。
    #[test]
    fn a_file_without_a_rules_table_still_loads() {
        let (_dir, repo) = temp_repo();
        let snapshot = sample();
        repo.save(&snapshot).expect("保存できるはず");

        let (loaded, failure) = repo.load();
        assert_eq!(failure, None);
        assert!(loaded.rules.is_empty());
        assert_eq!(loaded.tags, snapshot.tags);
    }
}
