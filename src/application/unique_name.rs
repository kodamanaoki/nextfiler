//! 生成物の一意名解決（#541 / #774 / #1079 / #1087）。
//!
//! 「同名があれば `New File (2)`, `New File (3)` … と送る」という規則（新規作成、
//! [`resolve_unique_name`]）と「複製は `foo.txt` → `foo~1.txt`, `foo~2.txt` … と送る」という
//! 規則（[`resolve_duplicate_name`]）、およびその判定に要る「フォルダー直下に名前が既にあるか」
//! （[`name_exists`]）を持つ。
//!
//! **UI スレッドから呼んではいけない**（#1079）。[`name_exists`] は最終的に
//! [`FileSystem::exists`] / [`WritableFileSystem::resolve_existing`] を叩き、クラウド FS では
//! `block_on_async` で同期化された HTTP になる。SharePoint は site/drive 解決込みで 1 回の
//! 判定が複数往復、同名が増えるほどループするので、UI スレッドで回すと数百 ms〜数秒固まる。
//! そのため新規ファイル作成（[`CreateFileJob`]）はワーカースレッド上でこれを解決し、
//! **実際に作られたパスを完了通知で UI へ返す**（Undo レコードはそれを見て確定する）。
//! 複製（#1087）は解決した名前をダイアログの初期値に使うので同じ形にはできず、解決だけを
//! [`DuplicateNameResolveJob`]（Concurrent レーン）へ出し、完了通知を受けてから入力ダイアログを
//! 開く（`.lnk` の参照先解決 #1054 と同じ形）。生成名はユーザーが確定してから投入するため、
//! Undo レコードは従来どおり投入時に組み立てられる。
//!
//! ローカル物理パス専用の経路（`.lnk` 作成 #882 / テンプレート作成 #884）は `exists` が
//! ローカルの syscall なので、投入前に UI スレッドで解決したままでよい。
//!
//! [`CreateFileJob`]: crate::application::job_manager::CreateFileJob
//! [`DuplicateNameResolveJob`]: crate::application::job_manager::DuplicateNameResolveJob
//! [`FileSystem::exists`]: crate::domain::file_system::FileSystem::exists
//! [`WritableFileSystem::resolve_existing`]: crate::domain::file_system::WritableFileSystem::resolve_existing

use crate::domain::file_system::{FileSystem, NameEquivalence};
use crate::domain::fs_boundary_path::join_child;
use std::path::Path;

/// 新規ファイルの基底名。衝突時は `New File (2)`, `New File (3)` … と送る。
pub const NEW_FILE_BASE_NAME: &str = "New File";

/// `base` を基に、`exists` が偽になる最初の名前を `base`, `base (2)`, `base (3)` … の順で返す。
///
/// `exists(name)` は当該フォルダー直下にその名前が既に存在すれば `true` を返すこと
/// （FS 能力に応じた判定は [`name_exists`]）。
pub fn resolve_unique_name<F>(base: &str, exists: F) -> String
where
    F: Fn(&str) -> bool,
{
    let mut name = base.to_string();
    let mut counter = 2;
    while exists(&name) {
        name = format!("{} ({})", base, counter);
        counter += 1;
    }
    name
}

/// 複製（duplicate）の候補名を `foo.txt` → `foo~1.txt`, `foo~2.txt` … の順で返す（#1087）。
///
/// `exists(name)` は当該フォルダー直下にその名前が既に存在すれば `true` を返すこと
/// （FS 能力に応じた判定は [`name_exists`]）。**UI スレッドから呼んではいけない**——
/// モジュールドキュメントのとおり、判定はクラウド FS で同期 HTTP になる。
///
/// 既に `foo~3.txt` のような名前を複製したときは連番を引き継いで `foo~4.txt` から探す
/// （`foo~3~1.txt` と重ねない）。拡張子は末尾へ残す。`presentation` から移設したもので、
/// 生成規則は従来と同一。
pub fn resolve_duplicate_name<F>(display_name: &str, exists: F) -> String
where
    F: Fn(&str) -> bool,
{
    // 名前の分解には `Path` を使うが、これは「ステム + 拡張子」の切り出しだけが目的で、
    // FS 境界のパスとしては扱わない（`display_name` は常に 1 セグメントの実名）。
    let as_path = Path::new(display_name);
    let mut base_name = display_name.to_string();
    let mut extension = String::new();
    if let Some(stem) = as_path.file_stem() {
        base_name = stem.to_string_lossy().to_string();
        if let Some(ext) = as_path.extension() {
            extension = format!(".{}", ext.to_string_lossy());
        }
    }

    // 番号は `u64` で数える。読み取る側は `u32` までなので、引き継いだ番号に足してもあふれない
    // ——連番（#2677）では利用者が打った名前（`a~4294967295.txt`）がそのまま基になる。
    let mut counter: u64 = 1;
    if let Some(tilde_pos) = base_name.rfind('~') {
        let suffix = &base_name[tilde_pos + 1..];
        if let Ok(existing_num) = suffix.parse::<u32>() {
            base_name = base_name[..tilde_pos].to_string();
            counter = u64::from(existing_num) + 1;
        }
    }

    let mut unique_name = format!("{}~{}{}", base_name, counter, extension);
    while exists(&unique_name) {
        counter += 1;
        unique_name = format!("{}~{}{}", base_name, counter, extension);
    }
    unique_name
}

/// 複数項目の複製名をまとめて解決する（#1427）。`display_names` と同順・同数で返す。
///
/// [`resolve_duplicate_name`] を 1 件ずつ呼ぶだけでは**バッチの中で名前がぶつかる**。判定は
/// 生成より前に全件走るので、`foo.txt` と `foo~1.txt` を同時に複製すると（`foo~1.txt` は
/// 実在するので）前者は `foo~2.txt`、後者も連番を引き継いで `foo~2.txt` になり、同じ名前を
/// 2 つ投入することになる。ここで返した名前を確保集合に積み、次の項目の `exists` に織り込む
/// ことで塞ぐ。
///
/// **確保集合の照合は `equivalence` で畳む**（PR#1744 レビュー P2）。生の文字列で比べると、
/// 既存名の判定（[`name_exists`] → FS 側の探索）が [`NameEquivalence`] に従うのと食い違う。
/// Box（`IgnoreCaseAndAccents`）で `foo.txt` と `FOO~1.txt` を同時に選ぶと、前者は既存の
/// `FOO~1.txt` を避けて `foo~2.txt` になるのに、後者は確保済みの `foo~2.txt` を見落として
/// `FOO~2.txt` を返す——Box 上では同じ名前なので、後から作るほうが失敗する。バッチ内重複を
/// キーで畳むのは一括リネーム（[`build_plan`]）・分割（[`split_plan`]）と同じ規約。
///
/// 確保集合を先に見るのは短絡のため——`exists` はクラウド FS で同期 HTTP になる（モジュール
/// ドキュメント）。**UI スレッドから呼んではいけない**のは単数版と同じ。
///
/// [`build_plan`]: crate::application::batch_rename::build_plan
/// [`split_plan`]: crate::application::file_split::split_plan
pub fn resolve_duplicate_names<F>(
    display_names: &[String],
    equivalence: NameEquivalence,
    exists: F,
) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let mut reserved: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut resolved = Vec::with_capacity(display_names.len());
    for display_name in display_names {
        let name = resolve_duplicate_name(display_name, |n| {
            reserved.contains(&equivalence.name_key(n)) || exists(n)
        });
        reserved.insert(equivalence.name_key(&name));
        resolved.push(name);
    }
    resolved
}

/// 1 つの項目を `count` 個に複製するときの連番名を解決する（#2677）。
///
/// 1 個目は `first`（ダイアログで確定した名前）をそのまま使う。**存在判定はしない**——N=1 の
/// 現行と同じく、既にあれば複製時に失敗する。2 個目以降は**直前に決まった名前**を基に
/// [`resolve_duplicate_name`]（`~N` 規則）で次の空きを取る。`first=a~1.txt`・既存 `a~2.txt` なら
/// `[a~1.txt, a~3.txt, a~4.txt]`、`first=b.txt` なら `[b.txt, b~1.txt, b~2.txt]`。
///
/// **直前の名前から数えるのは、`exists` を各候補につき 1 回で済ませるため**（PR セルフレビュー）。
/// 毎回 `first` から数え直すと、既存の番号を回ごとに問い合わせ直す——`exists` はクラウド FS で
/// 同期 HTTP（フラット ID では子の列挙）なので、999 個なら往復が個数 × 既存数になる。番号は
/// 単調に増えるので、直前より小さい番号を見直す必要は無い。
///
/// 確保集合は [`resolve_duplicate_names`] と同じく `equivalence` の `name_key` で畳む（直前から
/// 数えるので通常は当たらないが、`first` が `~N` を持たない名前で `first~1` と同値になる綴りの
/// ときの歯止め）。`count == 0` は空、`count == 1` は `[first]`。**UI スレッドから呼んではいけない**
/// のは同じ。
pub fn resolve_series_duplicate_names<F>(
    first: &str,
    count: usize,
    equivalence: NameEquivalence,
    exists: F,
) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let mut reserved: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut resolved = Vec::with_capacity(count);
    if count == 0 {
        return resolved;
    }
    reserved.insert(equivalence.name_key(first));
    resolved.push(first.to_string());
    while resolved.len() < count {
        let previous = resolved.last().expect("1 個目を入れてある");
        let name = resolve_duplicate_name(previous, |n| {
            reserved.contains(&equivalence.name_key(n)) || exists(n)
        });
        reserved.insert(equivalence.name_key(&name));
        resolved.push(name);
    }
    resolved
}

/// 1 回の複製で作れる個数の上限（#2677）。打ち間違い（`1000` のつもりで `10000` 等）で
/// 桁違いの生成物を作らないための歯止めで、連番の解決もこの数だけ往復する。
pub const MAX_DUPLICATE_COUNT: usize = 999;

/// 複製数欄の文字列を個数として読む（#2677）。前後の空白は無視し、`1..=MAX_DUPLICATE_COUNT`
/// の整数だけを受け付ける（空・0・上限超え・数字以外は `None`）。欄は `ES_NUMBER` だが貼り付けは
/// 通るので、ここが唯一の検証になる。
pub fn parse_duplicate_count(text: &str) -> Option<usize> {
    text.trim()
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=MAX_DUPLICATE_COUNT).contains(n))
}

/// フォルダー `dir` 直下に名前 `name` が既に存在するかを、FS 能力に応じて判定する。
///
/// フラットID系クラウド(Box/GD)は合成パスが有効な id にならず `exists` が常に false を返すため、
/// 既存同名を検知できず新規作成が 409 になる（#774）。書き込み能力があれば `resolve_existing`
/// （フラットIDは子を列挙して名前一致で実 id を解決）で判定し、未対応（`None` かつ書き込み前
/// create 不要＝階層パス系）や能力なしの FS は `exists` へフォールバックする。
///
/// フォールバックのパス組み立てに [`join_child`] を使うのが要点。`dir.join(name)` は Windows で
/// `\` を挿すため、URL / サーバー絶対パス / ID チェーンに対して FS 境界の規約を破る（#1079）。
pub fn name_exists(fs: &dyn FileSystem, dir: &Path, name: &str) -> bool {
    if let Some(w) = fs.as_writable() {
        match w.resolve_existing(dir, name) {
            Ok(Some(_)) => return true,
            Ok(None) if w.requires_create_before_write() => return false,
            _ => {}
        }
    }
    fs.exists(&join_child(dir, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;

    #[test]
    fn resolve_unique_name_returns_base_when_free() {
        assert_eq!(
            resolve_unique_name(NEW_FILE_BASE_NAME, |_n| false),
            "New File"
        );
    }

    #[test]
    fn resolve_unique_name_skips_taken_names() {
        // "New File" と "New File (2)" が既存 → "New File (3)"
        let existing: std::collections::HashSet<&str> =
            ["New File", "New File (2)"].into_iter().collect();
        let name = resolve_unique_name(NEW_FILE_BASE_NAME, |n| existing.contains(n));
        assert_eq!(name, "New File (3)");
    }

    #[test]
    fn resolve_duplicate_name_appends_first_free_number() {
        assert_eq!(resolve_duplicate_name("foo.txt", |_n| false), "foo~1.txt");
    }

    #[test]
    fn resolve_duplicate_name_finds_next_free_slot() {
        let existing: std::collections::HashSet<&str> =
            ["foo~1.txt", "foo~2.txt"].into_iter().collect();
        assert_eq!(
            resolve_duplicate_name("foo.txt", |n| existing.contains(n)),
            "foo~3.txt"
        );
    }

    #[test]
    fn resolve_duplicate_name_single_existing() {
        let existing: std::collections::HashSet<&str> = ["foo~1.txt"].into_iter().collect();
        assert_eq!(
            resolve_duplicate_name("foo.txt", |n| existing.contains(n)),
            "foo~2.txt"
        );
    }

    #[test]
    fn resolve_duplicate_name_input_already_has_tilde() {
        // 入力が既にチルダ連番付き (`foo~1.txt`) の場合は次番号から探索し、
        // 空きが埋まっていれば更に進める。
        let existing: std::collections::HashSet<&str> = ["foo~2.txt"].into_iter().collect();
        assert_eq!(
            resolve_duplicate_name("foo~1.txt", |n| existing.contains(n)),
            "foo~3.txt"
        );
    }

    #[test]
    fn resolve_duplicate_name_keeps_dirless_name_intact() {
        // #1087: 名前は 1 セグメントの実名として渡る（フラット ID クラウドでも実名）。
        // 拡張子なしでも、ドット始まり（拡張子ではなく名前の一部）でも壊さないこと。
        assert_eq!(resolve_duplicate_name("README", |_n| false), "README~1");
        assert_eq!(
            resolve_duplicate_name(".gitignore", |_n| false),
            ".gitignore~1"
        );
    }

    /// #1427: 同時に複製する項目どうしで名前がぶつからないこと。
    ///
    /// `foo.txt` と `foo~1.txt`（どちらも実在）を選んだ場合、単数版を 2 回呼ぶと**両方とも
    /// `foo~2.txt`** になる（判定は生成より前に走るので、1 件目が確保した名前が 2 件目からは
    /// 見えない）。確保集合を外すとこの検査が赤になる。
    #[test]
    fn resolve_duplicate_names_reserves_within_batch() {
        let existing: std::collections::HashSet<&str> =
            ["foo.txt", "foo~1.txt"].into_iter().collect();
        let names = vec!["foo.txt".to_string(), "foo~1.txt".to_string()];
        let resolved =
            resolve_duplicate_names(&names, NameEquivalence::Exact, |n| existing.contains(n));
        assert_eq!(resolved, vec!["foo~2.txt", "foo~3.txt"]);
    }

    /// #1427（PR#1744 レビュー P2）: 確保済みの名前も FS の名前同値規則で畳むこと。
    ///
    /// 既存名の判定は FS 側（Box の `find_existing` は `name_key` で畳む）に従うので、確保集合
    /// だけ生の文字列で比べると規則が食い違う。Box で `foo.txt` と `FOO~1.txt` を同時に選ぶと、
    /// 前者は既存の `FOO~1.txt` を避けて `foo~2.txt`、後者は**確保済みの `foo~2.txt` を
    /// 見落として** `FOO~2.txt` を返す——Box 上では同じ名前なので後から作るほうが失敗する。
    #[test]
    fn resolve_duplicate_names_folds_reservations_by_name_equivalence() {
        let equivalence = NameEquivalence::IgnoreCaseAndAccents;
        let existing: Vec<&str> = vec!["foo.txt", "FOO~1.txt"];
        let names = vec!["foo.txt".to_string(), "FOO~1.txt".to_string()];
        let resolved = resolve_duplicate_names(&names, equivalence, |n| {
            existing
                .iter()
                .any(|e| equivalence.name_key(e) == equivalence.name_key(n))
        });
        assert_eq!(resolved, vec!["foo~2.txt", "FOO~3.txt"]);
    }

    /// #2677: 既存名を避け、1 個目は `first` のまま。
    #[test]
    fn resolve_series_duplicate_names_skips_existing() {
        let existing: std::collections::HashSet<&str> = ["a~2.txt"].into_iter().collect();
        let resolved = resolve_series_duplicate_names("a~1.txt", 3, NameEquivalence::Exact, |n| {
            existing.contains(n)
        });
        assert_eq!(resolved, vec!["a~1.txt", "a~3.txt", "a~4.txt"]);
    }

    /// #2677: 連番の付いていない名前を打ったときは `~1` から。
    #[test]
    fn resolve_series_duplicate_names_numbers_from_a_typed_base() {
        let resolved =
            resolve_series_duplicate_names("b.txt", 3, NameEquivalence::Exact, |_n| false);
        assert_eq!(resolved, vec!["b.txt", "b~1.txt", "b~2.txt"]);
    }

    /// #2677: 既存名の照合も確保集合も `name_key` で畳む。確保集合を外すと 2 個目以降が
    /// 同じ名前になって落ちる。
    #[test]
    fn resolve_series_duplicate_names_folds_reservations_by_equivalence() {
        let equivalence = NameEquivalence::IgnoreCase;
        let resolved = resolve_series_duplicate_names("A~1.txt", 3, equivalence, |n| {
            equivalence.name_key(n) == "a~2.txt"
        });
        assert_eq!(resolved, vec!["A~1.txt", "A~3.txt", "A~4.txt"]);
        let keys: std::collections::HashSet<String> =
            resolved.iter().map(|n| equivalence.name_key(n)).collect();
        assert_eq!(keys.len(), resolved.len());
    }

    /// #2677: 既存名の問い合わせは候補ごとに 1 回だけ。毎回 `first` から数え直すと、既存の
    /// `a~2`〜`a~11` を個数の回数だけ問い合わせ直す（クラウドでは同期 HTTP の往復）。
    #[test]
    fn resolve_series_duplicate_names_asks_each_candidate_once() {
        let existing: std::collections::HashSet<String> =
            (2..=11).map(|n| format!("a~{n}.txt")).collect();
        let asked = std::cell::RefCell::new(Vec::<String>::new());
        let resolved = resolve_series_duplicate_names("a~1.txt", 5, NameEquivalence::Exact, |n| {
            asked.borrow_mut().push(n.to_string());
            existing.contains(n)
        });
        assert_eq!(
            resolved,
            vec!["a~1.txt", "a~12.txt", "a~13.txt", "a~14.txt", "a~15.txt"]
        );
        let asked = asked.into_inner();
        let unique: std::collections::HashSet<&String> = asked.iter().collect();
        assert_eq!(
            unique.len(),
            asked.len(),
            "同じ名前を 2 度問い合わせない: {asked:?}"
        );
    }

    /// #2677: 打たれた番号が `u32` の上限でもあふれない（連番では利用者の入力が基になる）。
    #[test]
    fn resolve_duplicate_name_does_not_overflow_at_the_largest_number() {
        assert_eq!(
            resolve_duplicate_name("a~4294967295.txt", |_n| false),
            "a~4294967296.txt"
        );
    }

    /// #2677: 0 個は空、1 個は `first` だけ（存在判定もしない）。
    #[test]
    fn resolve_series_duplicate_names_count_one_is_first_only() {
        assert!(
            resolve_series_duplicate_names("a.txt", 0, NameEquivalence::Exact, |_n| true)
                .is_empty()
        );
        assert_eq!(
            resolve_series_duplicate_names("a.txt", 1, NameEquivalence::Exact, |_n| true),
            vec!["a.txt"]
        );
    }

    /// #2677: 複製数は 1〜上限の整数だけ。境界の両側と、空・数字以外を見る。
    #[test]
    fn parse_duplicate_count_accepts_only_the_allowed_range() {
        assert_eq!(parse_duplicate_count("1"), Some(1));
        assert_eq!(parse_duplicate_count(" 3 "), Some(3));
        assert_eq!(parse_duplicate_count("999"), Some(MAX_DUPLICATE_COUNT));
        assert_eq!(parse_duplicate_count("1000"), None);
        assert_eq!(parse_duplicate_count("0"), None);
        assert_eq!(parse_duplicate_count(""), None);
        assert_eq!(parse_duplicate_count("-1"), None);
        assert_eq!(parse_duplicate_count("2a"), None);
    }

    /// 分音記号だけが違う名前も Box では同じ名前（`IgnoreCaseAndAccents`）。
    #[test]
    fn resolve_duplicate_names_folds_reservations_by_accent() {
        let names = vec!["test.txt".to_string(), "tèst.txt".to_string()];
        let resolved =
            resolve_duplicate_names(&names, NameEquivalence::IgnoreCaseAndAccents, |_n| false);
        assert_eq!(resolved, vec!["test~1.txt", "tèst~2.txt"]);
    }

    /// 区別する FS（`Exact`。sftp / ftp / webdav / Google Drive）では畳まない——`readme.txt` と
    /// `README.TXT` が共存できるので、畳むと空いている名前を使えなくなる。
    #[test]
    fn resolve_duplicate_names_keeps_case_apart_on_exact_filesystems() {
        let names = vec!["foo.txt".to_string(), "FOO.txt".to_string()];
        let resolved = resolve_duplicate_names(&names, NameEquivalence::Exact, |_n| false);
        assert_eq!(resolved, vec!["foo~1.txt", "FOO~1.txt"]);
    }

    /// 基底名が異なる項目は互いに影響しない（確保集合が過剰に効いていないこと）。
    #[test]
    fn resolve_duplicate_names_keeps_independent_bases_at_first_slot() {
        let names = vec!["a.txt".to_string(), "b.txt".to_string()];
        let resolved = resolve_duplicate_names(&names, NameEquivalence::Exact, |_n| false);
        assert_eq!(resolved, vec!["a~1.txt", "b~1.txt"]);
    }

    /// 1 件だけ渡したときは単数版と同じ結果になる（単一複製の経路も同じ関数に乗るため）。
    #[test]
    fn resolve_duplicate_names_matches_single_for_one_item() {
        let existing: std::collections::HashSet<&str> = ["foo~1.txt"].into_iter().collect();
        let names = vec!["foo.txt".to_string()];
        assert_eq!(
            resolve_duplicate_names(&names, NameEquivalence::IgnoreCase, |n| existing
                .contains(n)),
            vec![resolve_duplicate_name("foo.txt", |n| existing.contains(n))]
        );
    }

    #[test]
    fn name_exists_flat_id_cloud_detects_existing() {
        // #774: フラットID系(Box/GD)は `exists` が合成パスを引けず常に false になるが、
        // `resolve_existing` で既存同名を検知できること（旧実装は検知漏れ→409）。
        let fs = MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["New File"]);
        let dir = Path::new("box://0");
        assert!(name_exists(&fs, dir, "New File"));
        assert!(!name_exists(&fs, dir, "New File (2)"));
    }

    #[test]
    fn resolve_unique_name_numbers_flat_id_cloud() {
        // #774: フラットID系で既存 "New File" があれば "New File (2)" へ採番されること。
        let fs = MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["New File"]);
        let dir = PathBuf::from("box://0");
        let name = resolve_unique_name(NEW_FILE_BASE_NAME, |n| name_exists(&fs, &dir, n));
        assert_eq!(name, "New File (2)");
    }

    #[test]
    fn name_exists_hierarchical_fallback_to_exists() {
        // 階層系(ローカル/Dropbox/SMB): `resolve_existing` はデフォルト None・書き込み前 create 不要
        // のため、従来どおり `exists` へフォールバックすること。
        let fs = MockFileSystem::new(vec!["C:/dir/New File"]);
        let dir = Path::new("C:/dir");
        assert!(name_exists(&fs, dir, "New File"));
        assert!(!name_exists(&fs, dir, "Other"));
    }

    /// #1079: フォールバックの `exists` へ渡すパスは FS 境界の規約どおり `/` 区切りであること。
    /// `dir.join(name)` だと `.../Folder1\New File` になり、区切りを均さない FS で壊れる。
    #[test]
    fn name_exists_builds_url_paths_with_slash() {
        let url = "https://example.sharepoint.com/Shared%20Documents/Folder1";
        let existing = format!("{url}/New File");
        let fs = MockFileSystem::new(vec![existing.as_str()]);
        assert!(name_exists(&fs, Path::new(url), "New File"));
    }
}
