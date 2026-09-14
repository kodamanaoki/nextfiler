//! Everything バックエンド（#651）のテスト。
//!
//! IPC のバイト列は手組みで固定する（Win32 に触れない純関数）。実際に常駐する Everything へ
//! 投げるテストは `#[ignore]` で、開発機での実機検証（`--ignored`）にだけ回す。

use super::ipc::{self, Hit, IpcError, REQUEST_FLAGS};
use super::syntax::{base_prefix, build_search, supports_query};
use super::{EverythingIndex, hits_to_items};
use crate::domain::file_system::{FileType, VecSink};
use crate::domain::search_backend::SearchIndex;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn q(text: &str) -> SearchQuery {
    SearchQuery::parse_omnibar_text(text)
}

// ─── 構文 ────────────────────────────────────────────────────────────────

/// 基底は末尾 `\` 付きで引用する。`C:\base2\` を `C:\base` の配下と取り違えない形で、
/// 長パス接頭辞は索引の綴りに無いので剥がす。
#[test]
fn search_string_quotes_the_base_with_a_trailing_separator() {
    assert_eq!(base_prefix(Path::new(r"C:\Users\k")), r"C:\Users\k\");
    assert_eq!(base_prefix(Path::new(r"C:\")), r"C:\");
    assert_eq!(base_prefix(Path::new(r"\\?\C:\x")), r"C:\x\");
    assert_eq!(
        build_search(Path::new(r"C:\Users\k"), &q("report")),
        r#""C:\Users\k\" "report""#
    );
}

/// 語は 1 つの引用句にする。引用の外では `|` が OR・`!` が NOT・`ext:` が関数になる。
#[test]
fn search_string_quotes_the_term_as_one_literal_phrase() {
    let s = build_search(Path::new(r"C:\b"), &q("a|b !c ext:rs"));
    assert_eq!(s, r#""C:\b\" "a|b !c ext:rs""#);
}

/// 種類と日付の写像。拡張子グループは `;` 区切り、フォルダー / ファイルは関数、日付は `dm:>=`。
#[test]
fn search_string_maps_type_and_after() {
    let base = Path::new(r"C:\b");
    let image = build_search(base, &q("type:image"));
    assert!(image.starts_with(r#""C:\b\" ext:"#), "{image}");
    assert!(image.contains("jpg;") && image.contains(";png"), "{image}");
    assert_eq!(build_search(base, &q("type:folder")), r#""C:\b\" folder:"#);
    assert_eq!(build_search(base, &q("type:file")), r#""C:\b\" file:"#);
    assert_eq!(build_search(base, &q("type:pdf")), r#""C:\b\" ext:pdf"#);
    assert_eq!(
        build_search(base, &q("x after:2026-09-01")),
        r#""C:\b\" "x" dm:>=2026-09-01"#
    );
}

/// 索引で正確に表せない条件は引き受けない（レジストリが走査へ進む）。`tag:` はローカルで
/// 照合するので引き受ける。
#[test]
fn supports_query_declines_what_the_index_cannot_express() {
    assert!(!supports_query(&q("rep*")));
    assert!(!supports_query(&q("re?ort")));
    assert!(!supports_query(&SearchQuery::new("say \"hi\"")));
    assert!(!supports_query(&q("x content:needle")));
    assert!(!supports_query(&q("empty:folders")));
    assert!(supports_query(&q(
        "report type:image after:2026-01-01 tag:work"
    )));
    assert!(supports_query(&q("type:rs")));
    // `ext:` の値は引用で守れない。`;` は複数拡張子の区切りに、その他は演算子に読まれる。
    assert!(!supports_query(&q("type:foo;bar")));
    assert!(!supports_query(&q("type:a|b")));
    assert!(!supports_query(&q("type:a:b")));
    assert!(!supports_query(&q("type:a*")));
    assert!(supports_query(&q("type:tar.gz")));
}

// ─── 被覆（Everything.ini の除外設定）───────────────────────────────────

use super::coverage::{ExclusionRules, settings_file_for};

const INI_DEFAULT: &str = "[Everything]
exclude_list_enabled=1
exclude_hidden_files_and_folders=0
exclude_system_files_and_folders=0
include_only_files=
exclude_files=
ntfs_volume_include_onlys=\"\",\"\"
exclude_folders=
";

/// 除外の無い既定の設定はどの基底も覆う。
#[test]
fn default_exclusion_rules_cover_every_base() {
    let rules = ExclusionRules::parse(INI_DEFAULT);
    assert_eq!(
        rules,
        ExclusionRules {
            list_enabled: true,
            ..Default::default()
        }
    );
    assert_eq!(rules.covers_fully(r"C:\work\"), Ok(()));
}

/// 隠し/システムの除外・ファイルパターン・ボリュームの include-only はどの基底にも掛かる。
#[test]
fn global_exclusions_make_every_base_uncovered() {
    let hidden = ExclusionRules::parse(&INI_DEFAULT.replace(
        "exclude_hidden_files_and_folders=0",
        "exclude_hidden_files_and_folders=1",
    ));
    assert!(hidden.covers_fully(r"C:\work\").is_err());
    let files =
        ExclusionRules::parse(&INI_DEFAULT.replace("exclude_files=", "exclude_files=*.tmp;*.bak"));
    assert!(files.covers_fully(r"C:\work\").is_err());
    let only = ExclusionRules::parse(&INI_DEFAULT.replace(
        "ntfs_volume_include_onlys=\"\",\"\"",
        "ntfs_volume_include_onlys=\"\",\"C:\\work\\public\"",
    ));
    assert!(only.volume_include_only);
    assert!(only.covers_fully(r"C:\work\").is_err());
}

/// 除外フォルダーは基底と重なるときだけ効く（内側・祖先・基底そのもの）。無関係な場所の
/// 除外や、除外リスト自体が無効なら覆う。ワイルドカード入りはどこに掛かるか分からないので
/// 覆わない扱い。
#[test]
fn excluded_folders_matter_only_when_they_overlap_the_base() {
    let with = |folders: &str| {
        ExclusionRules::parse(
            &INI_DEFAULT.replace("exclude_folders=", &format!("exclude_folders={folders}")),
        )
    };
    assert!(
        with(r"C:\work\private").covers_fully(r"C:\work\").is_err(),
        "内側"
    );
    assert!(
        with(r"c:\WORK").covers_fully(r"C:\work\sub\").is_err(),
        "祖先（大小文字違い）"
    );
    assert!(
        with(r"C:\work").covers_fully(r"C:\work\").is_err(),
        "基底そのもの"
    );
    assert!(
        with(r"D:\other;C:\workshop")
            .covers_fully(r"C:\work\")
            .is_ok(),
        "無関係"
    );
    assert!(
        with(
            r"*
ode_modules"
        )
        .covers_fully(r"C:\work\")
        .is_err(),
        "ワイルドカード"
    );

    let disabled = ExclusionRules::parse(
        &INI_DEFAULT
            .replace("exclude_list_enabled=1", "exclude_list_enabled=0")
            .replace("exclude_folders=", r"exclude_folders=C:\work\private"),
    );
    assert_eq!(disabled.covers_fully(r"C:\work\"), Ok(()));
}

/// 設定の実体は実行ファイルの隣の `app_data` で決まる。`app_data=1` なら `%APPDATA%` 側、
/// 無ければ（ポータブル）隣のファイル自身。
#[test]
fn settings_file_follows_the_app_data_flag() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("Everything.exe");
    let beside = dir.path().join("Everything.ini");
    std::fs::write(
        &beside,
        "[Everything]
app_data=0
exclude_files=*.tmp
",
    )
    .unwrap();
    assert_eq!(settings_file_for(&exe), Some(beside.clone()));

    std::fs::write(
        &beside,
        "[Everything]
app_data=1
",
    )
    .unwrap();
    let appdata = std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("Everything").join("Everything.ini"))
        .filter(|p| p.is_file());
    assert_eq!(
        settings_file_for(&exe),
        appdata,
        "%APPDATA% 側（無ければ None）"
    );
}

// ─── IPC のバイト列 ──────────────────────────────────────────────────────

#[test]
fn request_layout_matches_the_query2_header() {
    use windows::Win32::Foundation::HWND;
    let bytes = ipc::encode_request(HWND(0x1234 as *mut _), "\"C:\\\" x", 7, 1000);
    let dword = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    assert_eq!(dword(0), 0x1234, "reply hwnd");
    assert_eq!(dword(2), 0, "search flags");
    assert_eq!(dword(3), 7, "offset");
    assert_eq!(dword(4), 1000, "max results");
    assert_eq!(dword(5), REQUEST_FLAGS);
    assert_eq!(dword(6), ipc::SORT_PATH_ASCENDING);
    let text: Vec<u16> = bytes[28..]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(
        String::from_utf16(&text[..text.len() - 1]).unwrap(),
        "\"C:\\\" x"
    );
    assert_eq!(*text.last().unwrap(), 0, "NUL terminated");
}

/// `EVERYTHING_IPC_LIST2` を手で組む。`items` は (flags, name, full_path, size, created, modified, attributes)。
fn encode_reply(total: u32, items: &[(u32, &str, &str, u64, u64, u64, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for dword in [
        total,
        items.len() as u32,
        0,
        REQUEST_FLAGS,
        ipc::SORT_PATH_ASCENDING,
    ] {
        out.extend_from_slice(&dword.to_le_bytes());
    }
    let header_len = 20 + items.len() * 8;
    let mut data = Vec::new();
    let mut table = Vec::new();
    for (flags, name, full, size, created, modified, attrs) in items {
        table.push((*flags, (header_len + data.len()) as u32));
        for s in [name, full] {
            let units: Vec<u16> = s.encode_utf16().collect();
            data.extend_from_slice(&(units.len() as u32).to_le_bytes());
            for u in &units {
                data.extend_from_slice(&u.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0]);
        }
        data.extend_from_slice(&size.to_le_bytes());
        data.extend_from_slice(&created.to_le_bytes());
        data.extend_from_slice(&modified.to_le_bytes());
        data.extend_from_slice(&attrs.to_le_bytes());
    }
    for (flags, off) in table {
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
    }
    out.extend_from_slice(&data);
    out
}

/// 1970-01-01 00:00:01 UTC の FILETIME。
const ONE_SECOND_AFTER_EPOCH: u64 = 116_444_736_000_000_000 + 10_000_000;

#[test]
fn reply_parser_reads_query2_items_in_request_flag_order() {
    let bytes = encode_reply(
        42,
        &[
            (
                1,
                "Program Files",
                r"C:\Program Files",
                0,
                0,
                ONE_SECOND_AFTER_EPOCH,
                0x11,
            ),
            (
                0,
                "報告.txt",
                r"C:\base\a\b\報告.txt",
                1234,
                ONE_SECOND_AFTER_EPOCH,
                0,
                0x20,
            ),
        ],
    );
    let reply = ipc::parse_reply(&bytes).unwrap();
    assert_eq!(reply.total, 42);
    assert_eq!(reply.offset, 0);
    assert_eq!(reply.hits.len(), 2);
    let folder = &reply.hits[0];
    assert_eq!(folder.name, "Program Files");
    assert_eq!(folder.full_path, r"C:\Program Files");
    assert!(folder.is_folder);
    assert_eq!(folder.attributes, 0x11);
    assert!(folder.created.is_none(), "FILETIME 0 は None");
    assert_eq!(
        folder.modified,
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
    );
    let file = &reply.hits[1];
    assert_eq!(file.name, "報告.txt");
    assert_eq!(file.full_path, r"C:\base\a\b\報告.txt");
    assert!(!file.is_folder);
    assert_eq!(file.size, 1234);
    assert!(file.created.is_some() && file.modified.is_none());
}

#[test]
fn reply_parser_rejects_a_truncated_buffer() {
    let bytes = encode_reply(1, &[(0, "x.txt", r"C:\x.txt", 1, 0, 0, 0x20)]);
    for cut in [3, 19, 25, 40, bytes.len() - 1] {
        assert!(
            matches!(ipc::parse_reply(&bytes[..cut]), Err(IpcError::Malformed(_))),
            "cut at {cut}"
        );
    }
    // 要求していないフラグ（未知ビット）が立った返信も壊れているとみなす。
    let mut odd = bytes.clone();
    odd[12..16].copy_from_slice(&0x8000_0000u32.to_le_bytes());
    assert!(matches!(
        ipc::parse_reply(&odd),
        Err(IpcError::Malformed(_))
    ));
}

// ─── 行の組み立て ────────────────────────────────────────────────────────

fn hit(name: &str, full: &str, attrs: u32) -> Hit {
    Hit {
        name: name.to_string(),
        full_path: full.to_string(),
        is_folder: attrs & 0x10 != 0,
        size: 0,
        created: None,
        modified: None,
        attributes: attrs,
    }
}

/// 所在は基点から見た親の名前列、基点直下は `None`、基点の外は捨てる。基底の綴りが違っても
/// （大小文字）同じ行になる。
#[test]
fn hits_become_items_relative_to_the_base_and_outsiders_are_dropped() {
    let mut cache = HashMap::new();
    let items = hits_to_items(
        r"c:\BASE\",
        vec![
            hit("f.txt", r"C:\base\a\b\f.txt", 0x20),
            hit("g.zip", r"C:\base\g.zip", 0x20),
            hit("a", r"C:\base\a", 0x10),
            hit("link", r"C:\base\a\link", 0x420),
            hit("h.txt", r"C:\other\h.txt", 0x20),
            hit("i.txt", r"C:\base2\i.txt", 0x20),
        ],
        &mut cache,
    );
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["f.txt", "g.zip", "a", "link"]);

    let deep = &items[0];
    assert_eq!(deep.path, PathBuf::from(r"C:\base\a\b\f.txt"));
    let rel = deep.relative_dir.as_ref().expect("深い行は所在を持つ");
    assert_eq!(rel.display(), r"a\b");
    assert_eq!(
        rel.location().cloned(),
        Some(VirtualPath::Physical(PathBuf::from(r"C:\base\a\b")))
    );
    assert_eq!(deep.file_type, FileType::File);

    assert!(items[1].relative_dir.is_none(), "基点直下は所在なし");
    assert_eq!(items[1].file_type, FileType::Archive);
    assert_eq!(items[2].file_type, FileType::Directory);
    assert_eq!(items[3].file_type, FileType::Symlink);
    assert_eq!(items[3].relative_dir.as_ref().unwrap().display(), "a");
    assert_eq!(cache.len(), 3, "所在はフォルダー単位で共有される");
}

// ─── 実機 ───────────────────────────────────────────────────────────────

/// 常駐する Everything へ実際に投げる。CI には Everything が無いので `--ignored` 専用。
/// 開発機（Everything 1.4.1.1032）での確認結果は `docs/dev/development/search_backends.md`。
#[test]
#[ignore = "requires a running Everything on the developer machine"]
fn live_everything_answers_for_the_repo_source_tree() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let index = EverythingIndex;
    assert!(
        index.covers(&src, None),
        "Everything must index the repository"
    );
    assert!(!index.covers(Path::new(r"C:\nonexistent_dir_651_xyz"), None));
    let mut sink = VecSink::default();
    index
        .search(&src, &q("search_query type:rs"), &mut sink, None)
        .unwrap();
    let hit = sink
        .items
        .iter()
        .find(|i| i.name == "search_query.rs")
        .expect("search_query.rs is found through the index");
    assert_eq!(
        hit.relative_dir.as_ref().unwrap().display(),
        r"domain\virtual_path"
    );
    assert!(hit.size > 0 && hit.last_modified.is_some());
    assert!(ipc::probe_version().is_some());
}
