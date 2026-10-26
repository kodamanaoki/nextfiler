//! 読み取りを閉じないと書けない FS（WPD）での分割・結合（#2800）のテスト。
//!
//! `BusyDeviceFs` は reader が生きている間の `open_write` / `rename` を BUSY 相当で拒み、
//! `open_write` の時点の reader 生存数とサイズヒントを控える。

use super::*;
use crate::domain::file_system::FileItem;
use crate::tests::mocks::{BusyDeviceFs, CallLog, MockFileSystem};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

const DIR: &str = "C:/work";

fn file_item(name: &str, size: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(format!("{DIR}/{name}")),
        FileType::File,
        size,
        None,
        0,
    )
}

fn payload(len: usize) -> Vec<u8> {
    (0..len as u32).map(|i| (i % 251) as u8).collect()
}

/// `files` の中身を持ち、一覧には `(名前, 一覧に載る大きさ)` を載せる BUSY 端末。
fn busy_fs(files: &[(&str, Vec<u8>, u64)], needs_closed: bool) -> BusyDeviceFs {
    let inner = MockFileSystem::new(vec![DIR]);
    let mut listing = Vec::new();
    for (name, data, listed_size) in files {
        inner.set_read_data(PathBuf::from(format!("{DIR}/{name}")), data.clone());
        listing.push(file_item(name, *listed_size));
    }
    inner.set_directory_listing(PathBuf::from(DIR), listing);
    let mut fs = BusyDeviceFs::new(inner, needs_closed, Arc::new(AtomicUsize::new(0)));
    // 結合は出力を開いてからパートを読むので、その向きの BUSY も再現する。
    fs.busy_while_writing = true;
    fs
}

/// 内側のモックに届いた削除（ごみ箱・恒久とも）の対象。
fn deletions(fs: &BusyDeviceFs) -> Vec<Vec<PathBuf>> {
    deletions_of(&fs.inner)
}

fn deletions_of(fs: &MockFileSystem) -> Vec<Vec<PathBuf>> {
    fs.get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(paths) | CallLog::DeleteItemsPermanently(paths) => Some(paths),
            _ => None,
        })
        .collect()
}

fn split(fs: &BusyDeviceFs, listed: u64, part_size: u64) -> Result<Vec<PathBuf>, AppError> {
    split_file(
        fs,
        Path::new("C:/work/data.bin"),
        "data.bin",
        Path::new(DIR),
        listed,
        part_size,
        "size",
        None,
        None,
    )
}

fn join(fs: &BusyDeviceFs) -> Result<PathBuf, AppError> {
    join_files(fs, "data.bin.001", Path::new(DIR), "data.bin", None, None)
}

/// 3 パート（1000 / 1000 / 500）に分けた中身。
fn parts_of(data: &[u8]) -> Vec<(&'static str, Vec<u8>, u64)> {
    ["data.bin.001", "data.bin.002", "data.bin.003"]
        .into_iter()
        .zip(data.chunks(1000))
        .map(|(name, chunk)| (name, chunk.to_vec(), chunk.len() as u64))
        .collect()
}

/// 分割は、どのパートの書き込みも出所の読み取りを閉じてから開く。中身は元どおり。
/// 落ちる条件: 出所を読みながらパートを書く（BUSY で失敗する／生存数が 0 でない）。
#[test]
fn split_on_busy_device_closes_source_before_each_part() {
    let data = payload(2500);
    let fs = busy_fs(&[("data.bin", data.clone(), 2500)], true);

    let parts = split(&fs, 2500, 1000).expect("BUSY 端末でも分割できる");

    assert_eq!(parts.len(), 3);
    assert_eq!(*fs.alive_at_open_write.lock().unwrap(), vec![0, 0, 0]);
    let written: Vec<u8> = parts
        .iter()
        .flat_map(|p| fs.inner.get_write_data(p).expect("パートが書かれている"))
        .collect();
    assert_eq!(written, data);
}

/// 結合は、出力の書き込みを全パートの読み取りを閉じてから開く。中身は元どおり。
/// 落ちる条件: 出力を開いたままパートを読む。
#[test]
fn join_on_busy_device_reads_all_parts_before_writing() {
    let data = payload(2500);
    let fs = busy_fs(&parts_of(&data), true);

    let out = join(&fs).expect("BUSY 端末でも結合できる");

    assert_eq!(*fs.alive_at_open_write.lock().unwrap(), vec![0]);
    assert_eq!(fs.inner.get_write_data(&out).expect("出力"), data);
}

/// 読み切った分割は、各パートへ実際に書く長さを申告する（最後の端数も）。
/// 落ちる条件: 最後のパートに `part_size` を申告する（WPD は申告より短いと確定しない）。
#[test]
fn split_hints_exact_part_lengths_when_spooled() {
    let fs = busy_fs(&[("data.bin", payload(2500), 2500)], true);

    split(&fs, 2500, 1000).expect("分割できる");

    assert_eq!(
        *fs.size_hints.lock().unwrap(),
        vec![Some(1000), Some(1000), Some(500)]
    );
}

/// 読み切った結合は、一覧の大きさが 0 でも読み切った実長を申告する。
/// 落ちる条件: 一覧の合計（0）を申告する。
#[test]
fn join_hints_spooled_length_even_when_listing_says_zero() {
    let data = payload(2500);
    let parts: Vec<_> = parts_of(&data)
        .into_iter()
        .map(|(name, bytes, _)| (name, bytes, 0))
        .collect();
    let fs = busy_fs(&parts, true);

    join(&fs).expect("結合できる");

    assert_eq!(*fs.size_hints.lock().unwrap(), vec![Some(2500)]);
}

/// 一覧が 0 バイトと言っていても、読み切った実長でパートの名前をまとめて確かめる。
/// 落ちる条件: 一覧の大きさで見積もった `.001` だけを確かめ、途中まで書いてから衝突に気づく。
#[test]
fn split_rechecks_names_when_spooled_length_exceeds_listing() {
    let fs = busy_fs(
        &[
            ("data.bin", payload(2500), 0),
            ("data.bin.003", b"old".to_vec(), 3),
        ],
        true,
    );

    let err = split(&fs, 0, 1000).expect_err("既存の .003 と衝突する");

    assert!(matches!(err, AppError::AlreadyExists(ref name) if name == "data.bin.003"));
    assert!(
        fs.alive_at_open_write.lock().unwrap().is_empty(),
        "パートを 1 個も書き始めていない"
    );
}

/// 読み取りを閉じなくても書ける FS は、従来どおり読みながら書く（一時ファイルを使わない）。
/// 落ちる条件: フラグの無い FS（ローカル・クラウド）まで読み切る。
#[test]
fn fs_without_flag_still_streams() {
    let data = payload(2500);
    let mut fs = busy_fs(&[("data.bin", data.clone(), 2500)], false);
    fs.busy_while_reading = false;
    fs.busy_while_writing = false;
    split(&fs, 2500, 1000).expect("分割できる");
    assert!(
        fs.alive_at_open_write
            .lock()
            .unwrap()
            .iter()
            .all(|&n| n == 1),
        "パートを書くとき出所の読み取りが開いている: {:?}",
        fs.alive_at_open_write.lock().unwrap()
    );
    assert_eq!(
        *fs.size_hints.lock().unwrap(),
        vec![Some(1000), Some(1000), Some(1000)],
        "読み切らない経路の申告は変えない"
    );

    let mut fs = busy_fs(&parts_of(&data), false);
    fs.busy_while_reading = false;
    fs.busy_while_writing = false;
    join(&fs).expect("結合できる");
    // 出力を開いた時点ではまだパートを読んでいない（読みながら書く形は、開いた後に読む）。
    assert_eq!(*fs.alive_at_open_write.lock().unwrap(), vec![0]);
    assert_eq!(*fs.size_hints.lock().unwrap(), vec![Some(2500)]);
}

/// 読み切りの途中でキャンセルすると `OperationCancelled` で止まり、何も書き始めず、何も消さない。
/// 落ちる条件: キャンセルを見ずに読み切って書く／別のエラーに化ける／まだ作っていない出力名を
/// 後始末が消す（列挙の後に別の誰かが置いた同名を恒久削除する。#2800 セルフレビュー）。
#[test]
fn cancel_while_spooling_leaves_nothing() {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut fs = busy_fs(&[("data.bin", payload(100_000), 100_000)], true);
    fs.cancel_on_read = Some(cancel.clone());
    let err = split_file(
        &fs,
        Path::new("C:/work/data.bin"),
        "data.bin",
        Path::new(DIR),
        100_000,
        1000,
        "1000",
        None,
        Some(&cancel),
    )
    .expect_err("キャンセルされる");
    assert!(matches!(err, AppError::OperationCancelled));
    assert!(fs.alive_at_open_write.lock().unwrap().is_empty());
    assert!(
        deletions(&fs).is_empty(),
        "作っていないものを消した: {:?}",
        deletions(&fs)
    );

    let cancel = Arc::new(AtomicBool::new(false));
    let mut fs = busy_fs(&parts_of(&payload(2500)), true);
    fs.cancel_on_read = Some(cancel.clone());
    let err = join_files(
        &fs,
        "data.bin.001",
        Path::new(DIR),
        "data.bin",
        None,
        Some(&cancel),
    )
    .expect_err("キャンセルされる");
    assert!(matches!(err, AppError::OperationCancelled));
    assert!(fs.alive_at_open_write.lock().unwrap().is_empty());
    assert!(
        deletions(&fs).is_empty(),
        "作っていないものを消した: {:?}",
        deletions(&fs)
    );
}

/// 進捗は読み切り（前半）から書き込み（後半）まで単調に増え、最後は分母に届く。
/// 落ちる条件: 書き込みに入ったところでバイト数が 0 へ戻る／完了が分母に届かない。
#[test]
fn spooled_progress_is_monotonic_and_reaches_the_totals() {
    type Sample = (usize, u64, usize, u64);
    let check = |samples: &[Sample]| {
        assert!(
            samples
                .windows(2)
                .all(|w| w[1].1 >= w[0].1 && w[1].0 >= w[0].0),
            "単調でない: {samples:?}"
        );
        let last = samples.last().expect("進捗が出ている");
        assert_eq!(
            (last.0, last.1),
            (last.2, last.3),
            "完了が分母に届く: {last:?}"
        );
        assert_eq!(last.3, 5000, "分母は実長の 2 倍");
    };
    let log = Arc::new(std::sync::Mutex::new(Vec::<Sample>::new()));
    let sink = log.clone();
    let progress = move |i: ProgressInfo| {
        sink.lock().unwrap().push((
            i.processed_items,
            i.processed_bytes,
            i.total_items,
            i.total_bytes,
        ))
    };

    let fs = busy_fs(&[("data.bin", payload(2500), 2500)], true);
    split_file(
        &fs,
        Path::new("C:/work/data.bin"),
        "data.bin",
        Path::new(DIR),
        2500,
        1000,
        "1000",
        Some(&progress),
        None,
    )
    .expect("分割できる");
    check(&std::mem::take(&mut *log.lock().unwrap()));

    let fs = busy_fs(&parts_of(&payload(2500)), true);
    join_files(
        &fs,
        "data.bin.001",
        Path::new(DIR),
        "data.bin",
        Some(&progress),
        None,
    )
    .expect("結合できる");
    check(&log.lock().unwrap());
}

/// 出力・パートの `open_write` が拒まれたら、その名前は消さない（自分は実体を作っていない）。
/// 落ちる条件: 書けなかった名前を後始末へ回す。
#[test]
fn rejected_open_write_deletes_nothing() {
    // 読み取りが開いていなくても書き込みを拒む端末（`alive` を外から 1 にしておく）。
    let fs = busy_fs(&parts_of(&payload(2500)), false);
    fs.alive.store(1, Ordering::SeqCst);
    join(&fs).expect_err("出力の書き込みが拒まれる");
    assert!(deletions(&fs).is_empty(), "{:?}", deletions(&fs));

    let fs = busy_fs(&[("data.bin", payload(2500), 2500)], true);
    fs.alive.store(1, Ordering::SeqCst);
    split(&fs, 2500, 1000).expect_err("パートの書き込みが拒まれる");
    assert!(deletions(&fs).is_empty(), "{:?}", deletions(&fs));
}

/// 先に実体を作る FS（Google Drive / Box）では、`open_write` が拒まれても `create_file` が作った
/// 器は自分の作ったものなので後始末で消す。
/// 落ちる条件: 後始末の対象を「`open_write` が通った後」だけに絞り、空の器が残る（次の分割・結合が
/// 同じ名前で `AlreadyExists` になる）。
#[test]
fn rejected_open_write_still_deletes_what_create_file_made() {
    let data = payload(2500);
    let fs = MockFileSystem::new(vec![DIR]).with_flat_id_children(DIR, vec!["data.bin"]);
    fs.set_read_data(PathBuf::from("C:/work/data.bin"), data.clone());
    fs.set_directory_listing(PathBuf::from(DIR), vec![file_item("data.bin", 2500)]);
    *fs.open_write_fail.lock().unwrap() = true;
    split_file(
        &fs,
        Path::new("C:/work/data.bin"),
        "data.bin",
        Path::new(DIR),
        2500,
        1000,
        "1000",
        None,
        None,
    )
    .expect_err("パートの書き込みが拒まれる");
    assert_eq!(
        deletions_of(&fs),
        vec![vec![PathBuf::from("C:/work/data.bin.001")]],
        "作った器を片付ける"
    );

    let parts = parts_of(&data);
    let fs = MockFileSystem::new(vec![DIR])
        .with_flat_id_children(DIR, parts.iter().map(|(name, _, _)| *name).collect());
    let mut listing = Vec::new();
    for (name, bytes, size) in &parts {
        fs.set_read_data(PathBuf::from(format!("{DIR}/{name}")), bytes.clone());
        listing.push(file_item(name, *size));
    }
    fs.set_directory_listing(PathBuf::from(DIR), listing);
    *fs.open_write_fail.lock().unwrap() = true;
    join_files(&fs, "data.bin.001", Path::new(DIR), "data.bin", None, None)
        .expect_err("出力の書き込みが拒まれる");
    assert_eq!(
        deletions_of(&fs),
        vec![vec![PathBuf::from("C:/work/data.bin")]],
        "作った器を片付ける"
    );
}
