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
    // 単純なマスクは索引で全名一致として表せる（#2217、`NameMatcher` と同じ答え）。
    assert!(supports_query(&q("rep*")));
    assert!(supports_query(&q("re?ort")));
    // `[` はマスクでない語では文字集合の目印にならず、走査もリテラルで部分一致する。
    assert!(supports_query(&q("[2024]report")));
    // `;` / `[` を含むマスクは、引用内で両方リテラルになり OR / 文字集合と答えが違う。
    assert!(!supports_query(&q("*.jpg;*.png")));
    assert!(!supports_query(&q("img[0-9]*")));
    // 前後に空白がある語は `NameMatcher::parse` の trim と引用句の読みが食い違う。
    assert!(!supports_query(&SearchQuery::new(" *.rs")));
    assert!(!supports_query(&SearchQuery::new("*.rs ")));
    assert!(!supports_query(&SearchQuery::new("say \"hi\"")));
    assert!(!supports_query(&q("x content:needle")));
    assert!(!supports_query(&q("empty:folders")));
    assert!(supports_query(&q(
        "report type:image after:2026-01-01 tag:work"
    )));
    assert!(supports_query(&q("type:rs")));
    // `ext:` の値は引用で守れない。`;` は複数拡張子の区切りに、その他は演算子に読まれる。
    assert!(!supports_query(&q("type:foo;bar")));
    // 正規表現の語は方言が別で走査の `regex` クレートと答えが揃わない（#1444）。
    assert!(!supports_query(&q("m/^report/")));
    assert!(!supports_query(&q("type:a|b")));
    assert!(!supports_query(&q("type:a:b")));
    assert!(!supports_query(&q("type:a*")));
    assert!(supports_query(&q("type:tar.gz")));
}

/// マスクも引用のまま渡す（引用内でもワイルドカードが効く。実測）。
#[test]
fn search_string_quotes_a_mask_verbatim() {
    assert_eq!(
        build_search(Path::new(r"C:\b"), &q("*.docx")),
        r#""C:\b\" "*.docx""#
    );
}

/// `size:` / `before:` / `attr:` は索引へ送らない（後段の `ItemFilter` へ委ねる, #1356）。
/// クエリ自体は引き受け、写像した検索文字列にこれらの条件が現れないことだけを見る。
#[test]
fn size_before_attr_are_left_to_the_post_filter() {
    let query = q("report size:>10MB before:2026-01-01 attr:hidden");
    assert!(supports_query(&query));
    let search = build_search(Path::new(r"C:\b"), &query);
    assert!(!search.contains("size"), "{search:?}");
    assert!(!search.contains("before"), "{search:?}");
    assert!(!search.contains("attr"), "{search:?}");
    assert!(!search.contains("dm:<"), "{search:?}");
}

// ─── 被覆（Everything.ini の索引範囲と除外設定）─────────────────────────

use super::coverage::{IndexSettings, config_override, settings_file_for};

/// 開発機の Everything 1.4.1.1032 の ini から、判定に関わる鍵だけを写したもの（`C:` を
/// 丸ごと索引、`Q:` は `home\x` をルートに索引、除外なし）。
const INI_DEFAULT: &str = "[Everything]\r\n\
exclude_list_enabled=1\r\n\
exclude_hidden_files_and_folders=0\r\n\
exclude_system_files_and_folders=0\r\n\
include_only_files=\r\n\
exclude_files=\r\n\
ntfs_volume_paths=\"C:\",\"Q:\"\r\n\
ntfs_volume_roots=\"\",\"home\\\\x\"\r\n\
ntfs_volume_includes=1,1\r\n\
ntfs_volume_include_onlys=\"\",\"\"\r\n\
refs_volume_paths=\r\n\
refs_volume_includes=\r\n\
folders=\r\n\
exclude_folders=\r\n";

fn ini(replacements: &[(&str, &str)]) -> IndexSettings {
    let mut text = INI_DEFAULT.to_string();
    for (from, to) in replacements {
        assert!(text.contains(from), "{from} は INI_DEFAULT に無い");
        text = text.replace(from, to);
    }
    IndexSettings::parse(&text)
}

/// 索引範囲: ボリューム丸ごと（`C:\`）と、ルート付きのボリューム（`Q:\home\x\`）。
#[test]
fn indexed_roots_come_from_volume_paths_and_roots() {
    let s = ini(&[]);
    assert_eq!(s.roots, vec![r"C:\", r"Q:\home\x\"]);
    assert_eq!(s.covers_fully(r"C:\work\"), Ok(()));
    assert_eq!(s.covers_fully(r"c:\"), Ok(()));
    assert_eq!(s.covers_fully(r"Q:\home\x\deep\"), Ok(()));
    assert!(
        s.covers_fully(r"Q:\home\").is_err(),
        "ルートより上は一部しか索引に無い"
    );
    assert!(s.covers_fully(r"Q:\other\").is_err());
    assert!(
        s.covers_fully(r"D:\share\").is_err(),
        "索引に無いボリューム"
    );
}

/// 「含めない」ボリュームと include-only を持つボリュームは範囲外。フォルダー索引は範囲内。
#[test]
fn excluded_and_include_only_volumes_do_not_count_as_roots() {
    let off = ini(&[("ntfs_volume_includes=1,1", "ntfs_volume_includes=1,0")]);
    assert!(off.covers_fully(r"Q:\home\x\").is_err());

    let only = ini(&[(
        "ntfs_volume_include_onlys=\"\",\"\"",
        "ntfs_volume_include_onlys=\"\",\"home\\\\x\\\\public\"",
    )]);
    assert!(only.covers_fully(r"Q:\home\x\").is_err());
    assert_eq!(
        only.covers_fully(r"C:\work\"),
        Ok(()),
        "他のボリュームには効かない"
    );

    // `folders=` は `exclude_folders=` の末尾にも現れるので、行頭ごと置き換える。
    let folder = ini(&[(
        "\r\nfolders=",
        "\r\nfolders=\"\\\\\\\\nas\\\\share\\\\docs\"",
    )]);
    assert_eq!(folder.covers_fully(r"\\nas\share\docs\2026\"), Ok(()));
    assert!(folder.covers_fully(r"\\nas\share\").is_err());
}

/// 隠し/システムの除外・ファイル名パターンはどの基底にも掛かる。
#[test]
fn global_exclusions_make_every_base_uncovered() {
    let hidden = ini(&[(
        "exclude_hidden_files_and_folders=0",
        "exclude_hidden_files_and_folders=1",
    )]);
    assert!(hidden.covers_fully(r"C:\work\").is_err());
    let files = ini(&[("exclude_files=", "exclude_files=*.tmp;*.bak")]);
    assert!(files.covers_fully(r"C:\work\").is_err());
}

/// 除外フォルダーは基底と重なるときだけ効く（内側・祖先・基底そのもの）。無関係な場所の
/// 除外や、除外リスト自体が無効なら覆う。ワイルドカード入りはどこに掛かるか分からないので
/// 覆わない扱い。
#[test]
fn excluded_folders_matter_only_when_they_overlap_the_base() {
    let with = |folders: &str| ini(&[("exclude_folders=", &format!("exclude_folders={folders}"))]);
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
        with(r"*\node_modules").covers_fully(r"C:\work\").is_err(),
        "ワイルドカード"
    );

    let disabled = ini(&[
        ("exclude_list_enabled=1", "exclude_list_enabled=0"),
        ("exclude_folders=", r"exclude_folders=C:\work\private"),
    ]);
    assert_eq!(disabled.covers_fully(r"C:\work\"), Ok(()));
}

/// 設定の実体はコマンドラインの `-config` が最優先。無ければ実行ファイルの隣の `app_data` で
/// 決まる: `app_data=1` なら `%APPDATA%` 側、無ければ（ポータブル）隣のファイル自身。
#[test]
fn settings_file_follows_config_override_then_the_app_data_flag() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("Everything.exe");
    let beside = dir.path().join("Everything.ini");
    std::fs::write(&beside, "[Everything]\r\napp_data=0\r\n").unwrap();

    assert_eq!(
        settings_file_for(&exe, r#""C:\tools\Everything.exe" -startup"#),
        Some(beside.clone())
    );
    assert_eq!(
        settings_file_for(
            &exe,
            r#""C:\tools\Everything.exe" -config "C:\my cfg\ev.ini""#
        ),
        Some(PathBuf::from(r"C:\my cfg\ev.ini")),
        "引用付きの絶対パス"
    );
    assert_eq!(
        settings_file_for(&exe, r#"Everything.exe -CONFIG custom.ini -startup"#),
        Some(dir.path().join("custom.ini")),
        "相対パスは実行ファイルのフォルダー基準・大文字小文字を区別しない"
    );
    assert_eq!(
        config_override(r#""C:\t\Everything.exe" -config"#),
        None,
        "値が無い"
    );

    std::fs::write(&beside, "[Everything]\r\napp_data=1\r\n").unwrap();
    let appdata = std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("Everything").join("Everything.ini"))
        .filter(|p| p.is_file());
    assert_eq!(
        settings_file_for(&exe, r#""C:\tools\Everything.exe""#),
        appdata,
        "%APPDATA% 側（無ければ None）"
    );
}

/// 引用カンマ形の中の `,` は区切りではない（Windows のフォルダー名に置ける）。単純に `,` で
/// 割ると `"C:\\foo,bar"` が `C:\foo` と `bar` になり、除外の重なりも索引ルートも見落とす
/// （PR#2096 のレビュー指摘）。`\"` のエスケープも同じ規則で読む。
#[test]
fn quoted_lists_keep_commas_and_escapes_inside_quotes() {
    // 除外フォルダーがカンマ入り: 基底がその内側なら覆っていない。
    let excluded = ini(&[(
        "exclude_folders=",
        r#"exclude_folders="C:\\foo,bar","D:\\x""#,
    )]);
    assert_eq!(excluded.folders, vec![r"C:\foo,bar", r"D:\x"]);
    assert!(excluded.covers_fully(r"C:\foo,bar\sub\").is_err());
    assert!(
        excluded.covers_fully(r"C:\foo\").is_ok(),
        "`C:\\foo` は除外されていない"
    );

    // フォルダー索引がカンマ入り: そのフォルダーの配下は範囲内、外は範囲外。
    let root = ini(&[("\r\nfolders=", "\r\nfolders=\"\\\\\\\\nas\\\\a,b\"")]);
    assert_eq!(root.covers_fully(r"\\nas\a,b\sub\"), Ok(()));
    assert!(root.covers_fully(r"\\nas\a\").is_err());

    // ボリュームの並列一覧でも位置がずれない。
    let roots = ini(&[(
        r#"ntfs_volume_roots="","home\\x""#,
        r#"ntfs_volume_roots="","x,y""#,
    )]);
    assert_eq!(roots.roots, vec![r"C:\", r"Q:\x,y\"]);

    // エスケープされた引用符。
    let quoted = ini(&[("exclude_folders=", r#"exclude_folders="C:\\say \"hi\"""#)]);
    assert_eq!(quoted.folders, vec![r#"C:\say "hi""#]);
}

/// 索引を引き受けるのは 1.4.x だけ。1.5 alpha が 1.4 と同じ窓を出していても版で弾く。
#[test]
fn only_everything_1_4_is_accepted_for_the_index() {
    assert!(ipc::is_supported_version([1, 4, 1, 1032]));
    assert!(ipc::is_supported_version([1, 4, 0, 0]));
    assert!(!ipc::is_supported_version([1, 5, 0, 1391]));
    assert!(!ipc::is_supported_version([1, 3, 4, 686]));
    assert!(!ipc::is_supported_version([2, 0, 0, 0]));
}

/// スイッチは `/` でも始められる（公式のコマンドライン仕様）。前方一致では拾わない。
#[test]
fn config_override_accepts_slash_switches() {
    assert_eq!(
        config_override(r#"Everything.exe /config "C:\my cfg\ev.ini""#),
        Some(PathBuf::from(r"C:\my cfg\ev.ini"))
    );
    assert_eq!(
        config_override("Everything.exe /CONFIG custom.ini"),
        Some(PathBuf::from("custom.ini"))
    );
    assert_eq!(config_override("Everything.exe -configx a.ini"), None);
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
        .as_chunks::<2>()
        .0
        .iter()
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

    // マスク（`*.rs`）は索引から答え、走査と同じ件数になる（#2217）。
    let mut mask_sink = VecSink::default();
    index
        .search(&src, &q("*.rs"), &mut mask_sink, None)
        .unwrap();
    assert_eq!(mask_sink.items.len(), count_rs_files(&src));

    assert!(ipc::probe_version().is_some());
    let parts = ipc::probe_version_parts(ipc::find_everything_window().unwrap()).unwrap();
    assert!(ipc::is_supported_version(parts), "{parts:?}");
    // 被覆の証明に使うコマンドラインが、相手プロセスの PEB から実際に読めること。
    let hwnd = ipc::find_everything_window().unwrap();
    let mut pid = 0u32;
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid))
    };
    let command_line = super::coverage::process_command_line(pid).expect("command line");
    assert!(
        command_line.to_ascii_lowercase().contains("everything"),
        "{command_line:?}"
    );
}

/// `.rs` ファイル数を `std::fs::read_dir` の再帰だけで数える（索引を経由しない独立の答え）。
fn count_rs_files(dir: &Path) -> usize {
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            count += count_rs_files(&path);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            count += 1;
        }
    }
    count
}
