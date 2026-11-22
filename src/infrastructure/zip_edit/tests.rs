use super::*;
use crate::domain::archive_provider::ArchiveProvider;
use crate::infrastructure::dos_time::dos_local_to_system_time;
use crate::infrastructure::local_filesystem::archive_source::testing::Script;
use crate::infrastructure::replace_file::{
    ERROR_UNABLE_TO_MOVE_REPLACEMENT, ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
};
use crate::infrastructure::zip_provider::ZipArchiveProvider;
use crate::tests::zip_fixtures::{
    SJIS_HYOU, SJIS_NIHONGO_TXT, build_legacy_zip, make_zip_with_raw_entry_names,
};
use chrono::{Datelike, Local, NaiveDate, Timelike};
use zip::CompressionMethod;
use zip::write::{ExtendedFileOptions, FileOptions};

const CP932: u32 = 932;

static REPLACE_COUNTS: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Counts (per path) when `apply` succeeded in replacing.
pub(super) fn record_replace(archive: &Path) {
    let mut map = REPLACE_COUNTS.lock().unwrap_or_else(|p| p.into_inner());
    *map.entry(lock_key(archive)).or_default() += 1;
}

/// The number of times replacing succeeded for that archive (a test-only observation port;
/// counted per path).
pub(crate) fn replace_count(archive: &Path) -> usize {
    let map = REPLACE_COUNTS.lock().unwrap_or_else(|p| p.into_inner());
    map.get(&lock_key(archive)).copied().unwrap_or(0)
}

/// `(name, Some(content))` is a file and `(name, None)` is a directory. Builds a UTF-8 archive
/// with the zip crate.
fn make_zip(path: &Path, entries: &[(&str, Option<&[u8]>)]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, content) in entries {
        let options = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        match content {
            Some(c) => {
                writer.start_file(*name, options).unwrap();
                writer.write_all(c).unwrap();
            }
            None => writer.add_directory(*name, options).unwrap(),
        }
    }
    writer.finish().unwrap();
}

/// Reads the (name, content) of every entry with the zip crate (for UTF-8 archives).
fn read_all(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut archive = ZipArchive::new(File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|i| {
            let mut f = archive.by_index(i).unwrap();
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            (f.name().unwrap().to_string(), data)
        })
        .collect()
}

fn names_sorted(path: &Path) -> Vec<String> {
    let mut v: Vec<String> = read_all(path).into_iter().map(|(n, _)| n).collect();
    v.sort();
    v
}

/// A central record as raw bytes.
struct Rec {
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    csize: u32,
    name: Vec<u8>,
    extra: Vec<u8>,
    offset: u32,
}

fn central_records(bytes: &[u8]) -> Vec<Rec> {
    let eocd = bytes
        .windows(4)
        .rposition(|w| w == SIG_EOCD.to_le_bytes())
        .unwrap();
    let n = u16_at(bytes, eocd + 10) as usize;
    let mut p = u32_at(bytes, eocd + 16) as usize;
    let mut out = Vec::new();
    for _ in 0..n {
        assert_eq!(u32_at(bytes, p), SIG_CENTRAL);
        let nl = u16_at(bytes, p + 28) as usize;
        let el = u16_at(bytes, p + 30) as usize;
        let cl = u16_at(bytes, p + 32) as usize;
        out.push(Rec {
            flags: u16_at(bytes, p + 8),
            method: u16_at(bytes, p + 10),
            time: u16_at(bytes, p + 12),
            date: u16_at(bytes, p + 14),
            crc: u32_at(bytes, p + 16),
            csize: u32_at(bytes, p + 20),
            name: bytes[p + 46..p + 46 + nl].to_vec(),
            extra: bytes[p + 46 + nl..p + 46 + nl + el].to_vec(),
            offset: u32_at(bytes, p + 42),
        });
        p += 46 + nl + el + cl;
    }
    out
}

/// The (extra, compressed data) on the local header side.
fn local_parts<'a>(bytes: &'a [u8], rec: &Rec) -> (Vec<u8>, &'a [u8]) {
    let o = rec.offset as usize;
    assert_eq!(u32_at(bytes, o), SIG_LOCAL);
    let nl = u16_at(bytes, o + 26) as usize;
    let el = u16_at(bytes, o + 28) as usize;
    assert_eq!(&bytes[o + 30..o + 30 + nl], rec.name.as_slice());
    let extra = bytes[o + 30 + nl..o + 30 + nl + el].to_vec();
    let data_start = o + 30 + nl + el;
    (extra, &bytes[data_start..data_start + rec.csize as usize])
}

fn extra_ids(extra: &[u8]) -> Vec<u16> {
    let mut ids = Vec::new();
    let mut i = 0;
    while i + 4 <= extra.len() {
        ids.push(u16_at(extra, i));
        i += 4 + u16_at(extra, i + 2) as usize;
    }
    ids
}

fn rec_named<'a>(recs: &'a [Rec], name: &str) -> &'a Rec {
    recs.iter()
        .find(|r| r.name == name.as_bytes())
        .unwrap_or_else(|| panic!("{name} is missing"))
}

/// The correct contents of an Info-ZIP Unicode Path for a name (version 1 + CRC-32 of the raw
/// name + UTF-8 name). The `zip` crate does not open an archive that has a field whose CRC does
/// not match.
fn unicode_path_field(name: &str) -> Vec<u8> {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in name.as_bytes() {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    let mut field = vec![1u8];
    field.extend_from_slice(&(!crc).to_le_bytes());
    field.extend_from_slice(name.as_bytes());
    field
}

const PLACEHOLDER_ID: u16 = 0x9999;

fn replace_all(haystack: &[u8], from: &[u8], to: &[u8]) -> (Vec<u8>, usize) {
    assert_eq!(from.len(), to.len());
    let mut out = haystack.to_vec();
    let mut hits = 0;
    let mut i = 0;
    while i + from.len() <= out.len() {
        if out[i..i + from.len()] == *from {
            out[i..i + to.len()].copy_from_slice(to);
            hits += 1;
            i += from.len();
        } else {
            i += 1;
        }
    }
    (out, hits)
}

fn plan() -> ArchiveEditPlan {
    ArchiveEditPlan::default()
}

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn local_time(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> SystemTime {
    dos_local_to_system_time(
        NaiveDate::from_ymd_opt(y, mo, d)
            .unwrap()
            .and_hms_opt(h, mi, s)
            .unwrap(),
    )
    .unwrap()
}

/// Even after a deletion, the raw name, UTF-8 flag and contents of the entries that were not
/// touched stay as they were. Rewriting with `raw_copy_file` would garble CP932 names by way of
/// CP437, so this pins that down.
#[test]
fn deleting_keeps_cp932_names_byte_identical() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    let hyou_sjis: &[u8] = b"\x95\\\x8e\xa6.txt"; // `表示.txt` (second byte is 0x5C)
    make_zip_with_raw_entry_names(
        &path,
        &[
            (hyou_sjis, b"hyouji"),
            (b"\x93\xfa.txt", b"nichi"),
            (SJIS_HYOU, b"hyou"),
            (SJIS_NIHONGO_TXT, b"gone"),
        ],
    );
    let before = std::fs::read(&path).unwrap();

    let mut p = plan();
    p.deletions.push("日本語.txt".into());
    apply(&path, CP932, &p, None).unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let recs = central_records(&bytes);
    assert_eq!(recs.len(), 3);
    let before_recs = central_records(&before);
    for (i, expected) in [hyou_sjis, b"\x93\xfa.txt".as_slice(), SJIS_HYOU]
        .iter()
        .enumerate()
    {
        assert_eq!(recs[i].name, *expected, "raw name of entry {i}");
        assert_eq!(
            recs[i].flags & FLAG_UTF8,
            0,
            "the UTF-8 flag was set on entry {i}"
        );
        let (_, data) = local_parts(&bytes, &recs[i]);
        let (_, before_data) = local_parts(&before, &before_recs[i]);
        assert_eq!(data, before_data);
        assert_eq!(recs[i].crc, before_recs[i].crc);
    }
    // It can also be read by the decoded names (`表` is a file).
    let index = read_index(&path, CP932).unwrap();
    let got: Vec<(&str, bool)> = index.iter().map(|e| (e.path.as_str(), e.is_dir)).collect();
    assert_eq!(
        got,
        vec![("表示.txt", false), ("日.txt", false), ("表", false)]
    );
}

#[test]
fn deleting_a_folder_removes_every_entry_under_the_prefix() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(
        &path,
        &[
            ("a/x", Some(b"1")),
            ("a/b/y", Some(b"2")),
            ("ab.txt", Some(b"3")),
        ],
    );
    let mut p = plan();
    p.deletions.push("a".into());
    apply(&path, CP_UTF8, &p, None).unwrap();
    assert_eq!(names_sorted(&path), vec!["ab.txt"]);
}

#[test]
fn deleting_the_last_child_keeps_the_parent_folder() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(&path, &[("d/only.txt", Some(b"1"))]);
    let mut p = plan();
    p.deletions.push("d/only.txt".into());
    apply(&path, CP_UTF8, &p, None).unwrap();
    assert_eq!(names_sorted(&path), vec!["d/"]);
    let index = read_index(&path, CP_UTF8).unwrap();
    assert_eq!(index.len(), 1);
    assert_eq!((index[0].path.as_str(), index[0].is_dir), ("d", true));
}

#[test]
fn added_entry_carries_the_given_local_dos_time() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(&path, &[("keep.txt", Some(b"k"))]);
    let src = dir.path().join("new.txt");
    std::fs::write(&src, b"new content").unwrap();

    let t = local_time(2024, 3, 5, 14, 30, 20);
    let mut p = plan();
    p.additions.push(ArchiveAddition {
        path: "sub/new.txt".into(),
        source: ArchiveAddSource::File(src),
        modified: Some(t),
    });
    apply(&path, CP_UTF8, &p, None).unwrap();

    let mut archive = ZipArchive::new(File::open(&path).unwrap()).unwrap();
    let f = archive.by_name("sub/new.txt").unwrap();
    let dt = f.last_modified().unwrap();
    // The wall clock of the input == the wall clock stored in the archive (what time it is in UTC
    // is not written; #1154)
    assert_eq!(
        (
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        ),
        (2024, 3, 5, 14, 30, 20)
    );
    let read_back = zip_utils::zip_datetime_to_system_time(dt).unwrap();
    let local: chrono::DateTime<Local> = read_back.into();
    assert_eq!(
        (
            local.year(),
            local.month(),
            local.day(),
            local.hour(),
            local.minute()
        ),
        (2024, 3, 5, 14, 30)
    );
}

#[test]
fn rename_rewrites_only_the_header_and_keeps_the_data() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    // Create an entry with an Info-ZIP Unicode Path.
    {
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        let mut options = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        options
            .add_extra_field(PLACEHOLDER_ID, unicode_path_field("file.txt"), false)
            .unwrap();
        writer.start_file("file.txt", options).unwrap();
        writer.write_all(b"file body file body file body").unwrap();
        for (name, body) in [
            ("old/a", &b"AAAA AAAA AAAA"[..]),
            ("old/b", b"BBBB BBBB BBBB"),
        ] {
            let o = FileOptions::<ExtendedFileOptions>::default()
                .compression_method(CompressionMethod::Deflated);
            writer.start_file(name, o).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
    }
    // At the time of adding, the name is not yet fixed and the `zip` crate cannot verify the CRC
    // of 0x7075, so put it in with a provisional ID and replace only that ID in the finished
    // archive with 0x7075.
    {
        let field = unicode_path_field("file.txt");
        let mut from = PLACEHOLDER_ID.to_le_bytes().to_vec();
        from.extend((field.len() as u16).to_le_bytes());
        from.extend(&field);
        let mut to = EXTRA_UNICODE_PATH.to_le_bytes().to_vec();
        to.extend_from_slice(&from[2..]);
        let bytes = std::fs::read(&path).unwrap();
        let (patched, hits) = replace_all(&bytes, &from, &to);
        assert!(hits >= 1);
        std::fs::write(&path, patched).unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let before_recs = central_records(&before);
    let (before_local_extra, _) = local_parts(&before, rec_named(&before_recs, "file.txt"));
    assert!(
        extra_ids(&before_local_extra).contains(&EXTRA_UNICODE_PATH),
        "precondition: the original has 0x7075"
    );

    let mut p = plan();
    p.renames.push(("file.txt".into(), "日本語.txt".into()));
    p.renames.push(("old".into(), "new".into()));
    apply(&path, CP_UTF8, &p, None).unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let recs = central_records(&bytes);
    for (old, new) in [
        ("file.txt", "日本語.txt"),
        ("old/a", "new/a"),
        ("old/b", "new/b"),
    ] {
        let b = rec_named(&before_recs, old);
        let r = rec_named(&recs, new);
        let (_, b_data) = local_parts(&before, b);
        let (r_extra, r_data) = local_parts(&bytes, r);
        assert_eq!(r_data, b_data, "{new}: compressed data");
        assert_eq!(
            (r.crc, r.method),
            (b.crc, b.method),
            "{new}: CRC and compression method"
        );
        assert!(!extra_ids(&r.extra).contains(&EXTRA_UNICODE_PATH));
        assert!(!extra_ids(&r_extra).contains(&EXTRA_UNICODE_PATH));
    }
    // A non-ASCII new name gets the UTF-8 flag; an ASCII new name does not.
    assert_ne!(rec_named(&recs, "日本語.txt").flags & FLAG_UTF8, 0);
    assert_eq!(rec_named(&recs, "new/a").flags & FLAG_UTF8, 0);
    let all = read_all(&path);
    let find = |n: &str| all.iter().find(|(name, _)| name == n).unwrap().1.clone();
    assert_eq!(find("日本語.txt"), b"file body file body file body");
    assert_eq!(find("new/b"), b"BBBB BBBB BBBB");
    assert!(!names_sorted(&path).iter().any(|n| n.starts_with("old/")));
}

#[test]
fn copy_keeps_the_original_and_adds_the_duplicate() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(
        &path,
        &[
            ("f.txt", Some(b"ff")),
            ("d/x", Some(b"xx")),
            ("d/y", Some(b"yy")),
        ],
    );
    let mut p = plan();
    p.copies.push(("f.txt".into(), "g.txt".into()));
    p.copies.push(("d".into(), "e".into()));
    apply(&path, CP_UTF8, &p, None).unwrap();

    let all = read_all(&path);
    let content = |n: &str| {
        all.iter()
            .find(|(name, _)| name == n)
            .map(|(_, c)| c.clone())
    };
    assert_eq!(all.len(), 3 + 3);
    assert_eq!(content("f.txt").unwrap(), b"ff");
    assert_eq!(content("g.txt").unwrap(), b"ff");
    assert_eq!(content("d/x").unwrap(), b"xx");
    assert_eq!(content("e/x").unwrap(), b"xx");
    assert_eq!(content("e/y").unwrap(), b"yy");
}

#[test]
fn retime_changes_only_the_dos_time() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    {
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        let mut options = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        options
            .add_extra_field(EXTRA_EXTENDED_TIMESTAMP, [1u8, 0, 0, 0, 0], false)
            .unwrap();
        writer.start_file("t.txt", options).unwrap();
        writer.write_all(b"timed timed timed").unwrap();
        let o = FileOptions::<ExtendedFileOptions>::default();
        writer.start_file("imp/child.txt", o).unwrap();
        writer.write_all(b"c").unwrap();
        writer.finish().unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let before_recs = central_records(&before);
    let (before_extra, _) = local_parts(&before, rec_named(&before_recs, "t.txt"));
    assert!(extra_ids(&before_extra).contains(&EXTRA_EXTENDED_TIMESTAMP));

    let t = local_time(2021, 8, 9, 10, 11, 12);
    let mut p = plan();
    p.retimes.push(("t.txt".into(), t));
    p.retimes.push(("imp".into(), t)); // an implicit directory
    apply(&path, CP_UTF8, &p, None).unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let recs = central_records(&bytes);
    let b = rec_named(&before_recs, "t.txt");
    let r = rec_named(&recs, "t.txt");
    let (r_extra, r_data) = local_parts(&bytes, r);
    let (_, b_data) = local_parts(&before, b);
    assert_eq!(r_data, b_data);
    assert_eq!((r.crc, r.method, r.csize), (b.crc, b.method, b.csize));
    assert_ne!((r.date, r.time), (b.date, b.time));
    let expected = system_time_to_dos_local(t).unwrap();
    assert_eq!((r.date, r.time), expected);
    assert!(!extra_ids(&r.extra).contains(&EXTRA_EXTENDED_TIMESTAMP));
    assert!(!extra_ids(&r_extra).contains(&EXTRA_EXTENDED_TIMESTAMP));
    // The time in the local header is the same.
    let o = r.offset as usize;
    assert_eq!((u16_at(&bytes, o + 12), u16_at(&bytes, o + 10)), expected);
    // An explicit entry is added for the implicit directory.
    let dir_rec = rec_named(&recs, "imp/");
    assert_eq!((dir_rec.date, dir_rec.time), expected);
    assert_eq!(read_all(&path).len(), 3);
}

#[test]
fn addition_replaces_an_existing_entry_of_the_same_name() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(
        &path,
        &[("same.txt", Some(b"old")), ("other.txt", Some(b"o"))],
    );
    let src = dir.path().join("src.txt");
    std::fs::write(&src, b"new").unwrap();
    let mut p = plan();
    p.additions.push(ArchiveAddition {
        path: "same.txt".into(),
        source: ArchiveAddSource::File(src),
        modified: None,
    });
    apply(&path, CP_UTF8, &p, None).unwrap();

    let all = read_all(&path);
    assert_eq!(all.iter().filter(|(n, _)| n == "same.txt").count(), 1);
    assert_eq!(all.iter().find(|(n, _)| n == "same.txt").unwrap().1, b"new");
    assert_eq!(all.len(), 2);
}

#[test]
fn rename_onto_an_existing_name_is_refused_without_writing() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(
        &path,
        &[
            ("a.txt", Some(b"a")),
            ("b.txt", Some(b"b")),
            ("d/x", Some(b"x")),
        ],
    );
    let before = std::fs::read(&path).unwrap();

    for (from, to) in [("a.txt", "b.txt"), ("a.txt", "d")] {
        let mut p = plan();
        p.renames.push((from.into(), to.into()));
        let err = apply(&path, CP_UTF8, &p, None).unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    let mut p = plan();
    p.copies.push(("a.txt".into(), "b.txt".into()));
    assert!(matches!(
        apply(&path, CP_UTF8, &p, None).unwrap_err(),
        AppError::AlreadyExists(_)
    ));
    let mut p = plan();
    p.deletions.push("missing".into());
    assert!(matches!(
        apply(&path, CP_UTF8, &p, None).unwrap_err(),
        AppError::PathNotFound(_)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn encrypted_zip64_and_prefixed_archives_are_refused_before_writing() {
    fn key_of(err: AppError) -> &'static str {
        match err {
            AppError::ArchiveError(ErrorDetail::Localized { key, .. }) => key,
            other => panic!("unexpected error: {other:?}"),
        }
    }
    let dir = tmp();
    let mut p = plan();
    p.deletions.push("x.txt".into());

    // Encrypted
    let encrypted = dir.path().join("enc.zip");
    {
        let mut writer = zip::ZipWriter::new(File::create(&encrypted).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .with_aes_encryption(zip::AesMode::Aes256, "pw");
        writer.start_file("x.txt", options).unwrap();
        writer.write_all(b"secret").unwrap();
        writer.finish().unwrap();
    }
    // ZIP64
    let zip64 = dir.path().join("z64.zip");
    {
        let mut writer = zip::ZipWriter::new(File::create(&zip64).unwrap());
        let options = zip::write::SimpleFileOptions::default().large_file(true);
        writer.start_file("x.txt", options).unwrap();
        writer.write_all(b"big?").unwrap();
        writer.finish().unwrap();
    }
    // With data at the front (equivalent to self-extracting)
    let prefixed = dir.path().join("sfx.zip");
    {
        let plain = dir.path().join("plain.zip");
        make_zip(&plain, &[("x.txt", Some(b"x"))]);
        let mut bytes = b"MZ-stub-bytes-0123456789".to_vec();
        bytes.extend(std::fs::read(&plain).unwrap());
        std::fs::write(&prefixed, bytes).unwrap();
    }

    for (path, key) in [
        (&encrypted, "error-detail-archive-write-encrypted"),
        (&zip64, "error-detail-archive-write-zip64"),
        (&prefixed, "error-detail-archive-write-layout"),
    ] {
        let before = std::fs::read(path).unwrap();
        assert_eq!(key_of(apply(path, CP_UTF8, &p, None).unwrap_err()), key);
        assert_eq!(key_of(read_index(path, CP_UTF8).unwrap_err()), key);
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
    // No temporary file is left either.
    let leftovers = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(leftovers, 4, "only enc / z64 / sfx / plain");
}

#[test]
fn a_cancelled_apply_leaves_the_original_untouched() {
    let dir = tmp();
    let archive_dir = dir.path().join("w");
    std::fs::create_dir(&archive_dir).unwrap();
    let path = archive_dir.join("a.zip");
    make_zip(&path, &[("a.txt", Some(b"a")), ("b.txt", Some(b"b"))]);
    let before = std::fs::read(&path).unwrap();

    let cancel = AtomicBool::new(true);
    let mut p = plan();
    p.deletions.push("a.txt".into());
    let err = apply(&path, CP_UTF8, &p, Some(&cancel)).unwrap_err();
    assert!(matches!(err, AppError::OperationCancelled), "{err:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let names: Vec<_> = std::fs::read_dir(&archive_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("a.zip")]);
}

/// The index of the editing route also decodes, with the configured code page, a name whose flag
/// is OFF and whose raw bytes happen to be valid UTF-8 (`name()` of zip 9 does not look at the
/// flag).
#[test]
fn read_index_decodes_flag_off_accidental_utf8_name_with_the_code_page() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    let raw: &[u8] = b"\xc2\xa9.txt";
    assert!(
        std::str::from_utf8(raw).is_ok(),
        "precondition: happens to be valid UTF-8"
    );
    make_zip_with_raw_entry_names(&path, &[(raw, b"body")]);

    let index = read_index(&path, 437).unwrap();
    let paths: Vec<&str> = index.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["┬⌐.txt"]);
}

#[test]
fn the_result_reads_back_with_the_app_provider() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    let hyou_sjis: &[u8] = b"\x95\\\x8e\xa6.txt";
    std::fs::write(
        &path,
        build_legacy_zip(&[
            (hyou_sjis, b"sjis body"),
            (b"old/n.txt", b"n body"),
            (b"del.txt", b"d"),
        ]),
    )
    .unwrap();
    let src = dir.path().join("add.txt");
    std::fs::write(&src, b"added body").unwrap();

    let mut p = plan();
    p.deletions.push("del.txt".into());
    p.renames.push(("old".into(), "new".into()));
    p.copies.push(("表示.txt".into(), "コピー.txt".into()));
    p.additions.push(ArchiveAddition {
        path: "dir/add.txt".into(),
        source: ArchiveAddSource::File(src),
        modified: Some(local_time(2022, 2, 2, 2, 2, 2)),
    });
    p.additions.push(ArchiveAddition {
        path: "empty.txt".into(),
        source: ArchiveAddSource::Empty,
        modified: None,
    });
    apply(&path, CP932, &p, None).unwrap();

    let provider = ZipArchiveProvider::with_code_page(CP932);
    let listed = provider.list_entries(&path, None).unwrap();
    let mut got: Vec<(String, bool)> = listed.iter().map(|e| (e.path.clone(), e.is_dir)).collect();
    got.sort();
    let mut expected: Vec<(String, bool)> = [
        ("表示.txt", false),
        ("new/n.txt", false),
        ("コピー.txt", false),
        ("dir/add.txt", false),
        ("empty.txt", false),
    ]
    .iter()
    .map(|(n, d)| (n.to_string(), *d))
    .collect();
    expected.sort();
    assert_eq!(got, expected);

    for (name, body) in [
        ("表示.txt", &b"sjis body"[..]),
        ("new/n.txt", b"n body"),
        ("コピー.txt", b"sjis body"),
        ("dir/add.txt", b"added body"),
        ("empty.txt", b""),
    ] {
        assert_eq!(
            provider.read_entry(&path, Path::new(name), None).unwrap(),
            body,
            "{name}"
        );
    }

    // Everything can also be read with the zip crate (with CRC verification).
    let mut archive = ZipArchive::new(File::open(&path).unwrap()).unwrap();
    assert_eq!(archive.len(), 5);
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).unwrap();
        let mut sink = Vec::new();
        f.read_to_end(&mut sink).unwrap();
    }
}

#[test]
fn archive_comment_is_preserved() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    {
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        writer
            .set_comment("書庫コメント / archive comment")
            .unwrap();
        writer
            .start_file("a.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"a").unwrap();
        writer.finish().unwrap();
    }
    let comment_before = ZipArchive::new(File::open(&path).unwrap())
        .unwrap()
        .comment()
        .to_vec();
    assert!(!comment_before.is_empty());

    let mut p = plan();
    p.additions.push(ArchiveAddition {
        path: "b.txt".into(),
        source: ArchiveAddSource::Empty,
        modified: None,
    });
    apply(&path, CP_UTF8, &p, None).unwrap();
    let comment_after = ZipArchive::new(File::open(&path).unwrap())
        .unwrap()
        .comment()
        .to_vec();
    assert_eq!(comment_after, comment_before);
}

#[test]
fn replace_count_counts_only_successful_replacements() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    let other = dir.path().join("other.zip");
    make_zip(&path, &[("a.txt", Some(b"a")), ("b.txt", Some(b"b"))]);
    make_zip(&other, &[("a.txt", Some(b"a"))]);
    assert_eq!(replace_count(&path), 0);

    let mut ok = plan();
    ok.deletions.push("a.txt".into());
    apply(&path, CP_UTF8, &ok, None).unwrap();
    assert_eq!(replace_count(&path), 1);
    // The TEMPORARY attribute of the temporary file does not remain on the archive after
    // replacement.
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
        let attributes = std::fs::metadata(&path).unwrap().file_attributes();
        assert_eq!(attributes & FILE_ATTRIBUTE_TEMPORARY, 0, "{attributes:#x}");
    }

    let mut bad = plan();
    bad.deletions.push("nope".into());
    apply(&path, CP_UTF8, &bad, None).unwrap_err();
    assert_eq!(replace_count(&path), 1, "failures are not counted");

    // Even when several edits are packed into one apply, the replacement happens once.
    let mut many = plan();
    many.renames.push(("b.txt".into(), "c.txt".into()));
    many.additions.push(ArchiveAddition {
        path: "d.txt".into(),
        source: ArchiveAddSource::Empty,
        modified: None,
    });
    apply(&path, CP_UTF8, &many, None).unwrap();
    assert_eq!(replace_count(&path), 2);
    assert_eq!(replace_count(&other), 0, "counted per path");
}

// ─── Cleanup after a failed replacement (#1477 self-review H1) ──────────────

/// A stand-in for `ReplaceFileW` / `MoveFileExW`. It moves real files to reproduce the state
/// after a Win32 failure.
struct FakeOps {
    /// The behavior of `replace`: whether it renames the archive to the backup name before
    /// returning.
    renames_archive_to_backup: bool,
    replace_error: u32,
    /// Whether to fail the move from temporary to archive.
    fail_move_new: bool,
    /// Whether to fail the restore from backup to archive.
    fail_restore: bool,
}

impl ReplaceOps for FakeOps {
    fn replace(&self, archive: &Path, _replacement: &Path, backup: &Path) -> Result<(), u32> {
        if self.renames_archive_to_backup {
            std::fs::rename(archive, backup).unwrap();
        }
        Err(self.replace_error)
    }

    fn move_file(&self, from: &Path, to: &Path, replace_existing: bool) -> Result<(), u32> {
        let fail = if replace_existing {
            self.fail_move_new
        } else {
            self.fail_restore
        };
        if fail {
            return Err(5);
        }
        std::fs::rename(from, to).map_err(|_| 5)
    }
}

/// Creates the original archive (`OLD`) and a temporary file holding the new contents (`NEW`).
fn replace_fixture(dir: &Path) -> (std::path::PathBuf, tempfile::TempPath) {
    let archive = dir.join("a.zip");
    std::fs::write(&archive, b"OLD").unwrap();
    let mut temp = tempfile::NamedTempFile::new_in(dir).unwrap();
    temp.write_all(b"NEW").unwrap();
    (archive, temp.into_temp_path())
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn replace_unable_to_move_replacement_2_puts_the_new_archive_in_place() {
    let dir = tmp();
    let (archive, temp) = replace_fixture(dir.path());
    let ops = FakeOps {
        renames_archive_to_backup: true,
        replace_error: ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
        fail_move_new: false,
        fail_restore: false,
    };
    replace_file_with(&archive, temp, &ops).unwrap();
    assert_eq!(std::fs::read(&archive).unwrap(), b"NEW");
    assert_eq!(
        dir_names(dir.path()),
        ["a.zip"],
        "neither the backup nor the temporary file is left"
    );
}

#[test]
fn replace_unable_to_move_replacement_keeps_the_original() {
    let dir = tmp();
    let (archive, temp) = replace_fixture(dir.path());
    let ops = FakeOps {
        renames_archive_to_backup: false,
        replace_error: ERROR_UNABLE_TO_MOVE_REPLACEMENT,
        fail_move_new: false,
        fail_restore: false,
    };
    let err = replace_file_with(&archive, temp, &ops).unwrap_err();
    assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");
    assert_eq!(std::fs::read(&archive).unwrap(), b"OLD");
    assert_eq!(
        dir_names(dir.path()),
        ["a.zip"],
        "the temporary file is deleted"
    );
}

#[test]
fn a_failed_restore_keeps_the_backup() {
    // Even if temporary → archive fails, the original is restored from the backup.
    let dir = tmp();
    let (archive, temp) = replace_fixture(dir.path());
    let ops = FakeOps {
        renames_archive_to_backup: true,
        replace_error: ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
        fail_move_new: true,
        fail_restore: false,
    };
    let err = replace_file_with(&archive, temp, &ops).unwrap_err();
    assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");
    assert_eq!(std::fs::read(&archive).unwrap(), b"OLD");
    assert_eq!(dir_names(dir.path()), ["a.zip"]);

    // If the restore also fails, the original contents stay in the backup (not deleted).
    let dir = tmp();
    let (archive, temp) = replace_fixture(dir.path());
    let ops = FakeOps {
        renames_archive_to_backup: true,
        replace_error: ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
        fail_move_new: true,
        fail_restore: true,
    };
    replace_file_with(&archive, temp, &ops).unwrap_err();
    assert!(!archive.exists());
    let left = dir_names(dir.path());
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].starts_with("a.zip.~nfbak"), "{left:?}");
    assert_eq!(std::fs::read(dir.path().join(&left[0])).unwrap(), b"OLD");
}

// ─── How access denial is mapped (#2710) ────────────────────────────────────

/// A 5 from `ReplaceFileW` is `WriteAccessDenied` (naming the archive) for a local archive. The
/// archive is intact, and neither the backup nor the temporary file is left.
#[test]
fn replace_access_denied_is_write_access_denied_for_a_local_archive() {
    let dir = tmp();
    let (archive, temp) = replace_fixture(dir.path());
    let ops = FakeOps {
        renames_archive_to_backup: false,
        replace_error: 5,
        fail_move_new: false,
        fail_restore: false,
    };
    let err = replace_file_with(&archive, temp, &ops).unwrap_err();
    assert!(
        matches!(&err, AppError::WriteAccessDenied(p) if *p == archive.display().to_string()),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&archive).unwrap(), b"OLD");
    assert_eq!(dir_names(dir.path()), ["a.zip"]);
}

/// In use (32) stays, as before, "possibly in use by another program". It is not confused with 5.
#[test]
fn replace_sharing_violation_stays_replace_failed() {
    let dir = tmp();
    let (archive, temp) = replace_fixture(dir.path());
    let ops = FakeOps {
        renames_archive_to_backup: false,
        replace_error: 32,
        fail_move_new: false,
        fail_restore: false,
    };
    let err = replace_file_with(&archive, temp, &ops).unwrap_err();
    let expected = AppError::ArchiveError(ErrorDetail::key(
        "error-detail-archive-write-replace-failed",
    ));
    assert_eq!(format!("{err:?}"), format!("{expected:?}"));
    assert_eq!(std::fs::read(&archive).unwrap(), b"OLD");
}

/// For an archive with the read-only attribute, the real `ReplaceFileW` returns 5 (measured in
/// #2710). It is refused as a write denial, changing neither the archive's bytes nor its
/// attributes, and leaving no working file.
#[test]
fn a_read_only_archive_is_refused_as_write_access_denied() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(&path, &[("a.txt", Some(b"a"))]);
    let before = std::fs::read(&path).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).unwrap();

    let mut p = plan();
    p.additions.push(empty_file("b.txt"));
    let result = apply(&path, CP_UTF8, &p, None);

    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    let was_read_only = perms.readonly();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).unwrap();

    let err = result.unwrap_err();
    assert!(
        matches!(&err, AppError::WriteAccessDenied(p) if *p == path.display().to_string()),
        "{err:?}"
    );
    assert!(was_read_only, "the attribute is not removed");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(dir_names(dir.path()), ["a.zip"]);
}

/// Removes the deny ACE before letting the tempdir be deleted. If it were left on, the container
/// could not be deleted and cleanup would remain.
struct DenyAceGuard {
    dir: std::path::PathBuf,
    sid: &'static str,
}

impl Drop for DenyAceGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("icacls")
            .args([
                &*self.dir.to_string_lossy(),
                "/remove:d",
                &format!("*{}", self.sid),
            ])
            .output();
    }
}

/// In a folder that refuses file creation (a reproduction of a protected location), it becomes 5
/// when the temporary file is created. The archive can be read, so this is not confused with a
/// read denial, and it names the archive as a write denial.
#[test]
fn a_folder_refusing_file_creation_is_refused_as_write_access_denied() {
    let sid = crate::infrastructure::user_sid::current_user_sid().expect("user SID");
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(&path, &[("a.txt", Some(b"a"))]);
    let before = std::fs::read(&path).unwrap();

    let _guard = DenyAceGuard {
        dir: dir.path().to_path_buf(),
        sid,
    };
    // WD = file creation (FILE_ADD_FILE for a folder). Not inherited.
    let out = std::process::Command::new("icacls")
        .args([
            &*dir.path().to_string_lossy(),
            "/deny",
            &format!("*{sid}:(WD)"),
        ])
        .output()
        .expect("failed to launch icacls");
    assert!(out.status.success(), "icacls /deny failed: {out:?}");

    let mut p = plan();
    p.deletions.push("a.txt".into());
    let err = apply(&path, CP_UTF8, &p, None).unwrap_err();
    assert!(
        matches!(&err, AppError::WriteAccessDenied(p) if *p == path.display().to_string()),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(dir_names(dir.path()), ["a.zip"]);
}

// ─── Momentary drops of the reader (#2710) ──────────────────────────────────

/// `ERROR_UNEXP_NET_ERR`. A transient NAS error (a kind that `ArchiveSource` reopens and
/// resumes).
const UNEXP_NET_ERR: i32 = 59;

/// The means of opening a reader whose contents are `bytes`. Applies `prepare` to the `Script`
/// opened as the `n`-th one (0-based; 0 is for the EOCD check and the copying of byte ranges,
/// 1 is `ZipArchive`).
fn scripted_open<'a>(
    bytes: Vec<u8>,
    cancel: Option<&'a AtomicBool>,
    prepare: impl Fn(usize, &Script) + 'a,
) -> impl FnMut() -> io::Result<(Box<dyn ReadSeek + 'a>, SourceFailure)> + 'a {
    let mut n = 0;
    move || {
        let script = Script::new(bytes.clone());
        prepare(n, &script);
        n += 1;
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, cancel)?;
        let failure = source.failure();
        Ok((Box::new(source) as Box<dyn ReadSeek + 'a>, failure))
    }
}

fn two_entry_zip(dir: &Path) -> (std::path::PathBuf, Vec<u8>) {
    let path = dir.join("a.zip");
    make_zip(
        &path,
        &[("a.txt", Some(b"alpha")), ("b.txt", Some(b"beta"))],
    );
    let bytes = std::fs::read(&path).unwrap();
    (path, bytes)
}

/// Even if both of the two readers drop momentarily once each, they reopen and the edit
/// finishes. With a plain `File` the whole operation failed (the archive does not change, but it
/// is noticeable when editing a large archive on a NAS).
#[test]
fn a_transient_read_failure_while_editing_is_resumed() {
    let dir = tmp();
    let (path, bytes) = two_entry_zip(dir.path());
    let mut p = plan();
    p.deletions.push("a.txt".into());
    let mut open = scripted_open(bytes, None, |_, s| {
        s.schedule_read_failure(0, UNEXP_NET_ERR)
    });
    apply_with(&path, CP_UTF8, &p, None, &mut open).unwrap();
    assert_eq!(
        read_all(&path),
        vec![("b.txt".to_string(), b"beta".to_vec())]
    );
}

/// A failure on the `ZipArchive` side after the resumptions are used up comes back as the causing
/// `Io`, not as archive corruption (`ArchiveError`). The archive is not changed by a single byte.
#[test]
fn an_exhausted_resume_is_an_io_error_not_a_damaged_archive() {
    let dir = tmp();
    let (path, bytes) = two_entry_zip(dir.path());
    let mut p = plan();
    p.deletions.push("a.txt".into());
    let mut open = scripted_open(bytes.clone(), None, |n, s| {
        if n == 1 {
            for _ in 0..8 {
                s.schedule_read_failure(0, UNEXP_NET_ERR);
            }
        }
    });
    let err = apply_with(&path, CP_UTF8, &p, None, &mut open).unwrap_err();
    assert!(
        matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(UNEXP_NET_ERR)),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(dir_names(dir.path()), ["a.zip"]);
}

/// A momentary drop after cancellation makes the reader return the original I/O failure without
/// resuming. It is returned as a cancellation, not as "I/O error" (#2710 self-review M1).
#[test]
fn a_transient_failure_after_cancellation_is_reported_as_cancelled() {
    let dir = tmp();
    let (path, bytes) = two_entry_zip(dir.path());
    let mut p = plan();
    p.deletions.push("a.txt".into());
    let token = AtomicBool::new(true);
    let mut open = scripted_open(bytes.clone(), Some(&token), |_, s| {
        s.schedule_read_failure(0, UNEXP_NET_ERR)
    });
    let err = apply_with(&path, CP_UTF8, &p, Some(&token), &mut open).unwrap_err();
    assert!(matches!(err, AppError::OperationCancelled), "{err:?}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

// ─── Name clashes between files and folders (#1477 self-review H3) ──────────

fn empty_file(path: &str) -> ArchiveAddition {
    ArchiveAddition {
        path: path.into(),
        source: ArchiveAddSource::Empty,
        modified: None,
    }
}

#[test]
fn a_file_cannot_replace_a_folder_and_a_folder_cannot_land_on_a_file() {
    let dir = tmp();
    let path = dir.path().join("a.zip");
    make_zip(
        &path,
        &[("a/x", Some(b"x")), ("e/", None), ("f", Some(b"f"))],
    );
    let before = std::fs::read(&path).unwrap();
    let refused = |p: ArchiveEditPlan| {
        let err = apply(&path, CP_UTF8, &p, None).unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "nothing is written");
    };

    // (1) A file contends with a folder that has contents / an explicit folder / a child in the
    // same plan.
    let mut p = plan();
    p.additions.push(empty_file("a"));
    refused(p);
    let mut p = plan();
    p.additions.push(empty_file("e"));
    refused(p);
    let mut p = plan();
    p.additions.push(empty_file("n"));
    p.additions.push(empty_file("n/y"));
    refused(p);

    // (2) A folder lands on an existing file.
    let mut p = plan();
    p.additions.push(ArchiveAddition {
        path: "f".into(),
        source: ArchiveAddSource::Directory,
        modified: None,
    });
    refused(p);

    // (3) An ancestor is a file. Whether by addition, rename or duplication.
    let mut p = plan();
    p.additions.push(empty_file("f/z"));
    refused(p);
    let mut p = plan();
    p.additions.push(empty_file("a/x/deep"));
    refused(p);
    let mut p = plan();
    p.renames.push(("a/x".into(), "f/q".into()));
    refused(p);
    let mut p = plan();
    p.copies.push(("a/x".into(), "f/q".into()));
    refused(p);

    // A legitimate replacement (file → file) goes through.
    let mut p = plan();
    p.additions.push(empty_file("f"));
    apply(&path, CP_UTF8, &p, None).unwrap();
}

// ── `.` segments (#3193) ────────────────────────────────────────────────────

/// The names Windows' `tar.exe -a -cf x.zip .` (bsdtar 3.8.9) writes, in its order.
const TAR_DOT_ENTRIES: &[(&[u8], &[u8])] = &[
    (b"./", b""),
    (b"./folder/", b""),
    (b"./hello.txt", b"hello"),
    (b"./folder/inner.txt", b"inner"),
];

/// Renaming and deleting an entry of a `./`-prefixed zip finds it by the plain path the listing
/// shows. Fails with `PathNotFound` if the editor keeps the `.` segments in its index.
#[test]
fn dot_prefixed_zip_rename_and_delete_find_the_entry() {
    let dir = tmp();
    let path = dir.path().join("dot.zip");
    make_zip_with_raw_entry_names(&path, TAR_DOT_ENTRIES);

    let mut p = plan();
    p.renames.push(("folder".into(), "renamed".into()));
    p.deletions.push("hello.txt".into());
    apply(&path, CP_UTF8, &p, None).unwrap();

    // The untouched `./` is carried over verbatim; the renamed entries get their new plain names.
    assert_eq!(
        names_sorted(&path),
        vec!["./", "renamed/", "renamed/inner.txt"]
    );
    let provider = ZipArchiveProvider::default();
    let root = provider.list_directory(&path, Path::new(""), None).unwrap();
    assert_eq!(
        root.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["renamed"]
    );
    assert_eq!(
        provider
            .read_entry(&path, Path::new("renamed/inner.txt"), None)
            .unwrap(),
        b"inner"
    );

    // The index the editor checks against holds the plain paths too.
    let index = read_index(&path, CP_UTF8).unwrap();
    let mut paths: Vec<&str> = index.iter().map(|e| e.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, ["", "renamed", "renamed/inner.txt"]);
}

/// A zip that stores both `./a.txt` and `a.txt` is refused for editing before anything is written:
/// every edit of `a.txt` would hit both, and a rename would write two entries of the same name.
/// Fails if the collision is let through (the rename then succeeds).
#[test]
fn entries_differing_only_in_dot_segments_are_refused_for_editing() {
    let dir = tmp();
    let path = dir.path().join("both.zip");
    make_zip_with_raw_entry_names(&path, &[(b"./a.txt", b"dotted"), (b"a.txt", b"plain")]);
    let before = std::fs::read(&path).unwrap();

    let corrupt_key = |err: AppError| match err {
        AppError::ArchiveError(ErrorDetail::Localized { key, .. }) => key,
        other => panic!("unexpected error: {other:?}"),
    };
    let mut p = plan();
    p.renames.push(("a.txt".into(), "b.txt".into()));
    assert_eq!(
        corrupt_key(apply(&path, CP_UTF8, &p, None).unwrap_err()),
        "error-detail-archive-write-corrupt"
    );
    assert_eq!(
        corrupt_key(read_index(&path, CP_UTF8).unwrap_err()),
        "error-detail-archive-write-corrupt"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
