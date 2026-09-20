//! ファイル検証（#643）のハッシュ計算ジョブ。
//!
//! ダイジェストそのものは `application::file_hash` のユニットテストが公開テストベクターで
//! 押さえているので、ここは**ジョブとしての振る舞い**——FS からの読み出し、1 件失敗しても
//! 続けること、キャンセルの伝播、進捗の意味——を見る。

use super::super::*;
use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget};
use crate::application::file_signature::{
    FileIdentity, SignatureReport, SignatureTrust, SignatureVerifier,
};
use crate::domain::file_system::ProgressInfo;
use crate::tests::mocks::{CallLog, CapturingFileOperationNotifier, MockFileSystem};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// `"abc"` の SHA-256（NIST の公開テストベクター）。
const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn target(name: &str, size: u64) -> HashTarget {
    HashTarget {
        path: PathBuf::from(format!(r"C:\work\{name}")),
        name: name.to_string(),
        size,
    }
}

/// ジョブを単体で（ワーカースレッドを介さず）実行する。集めた進捗も返す。
fn run(job: &dyn FileJob, token: &AtomicBool) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| seen.lock().unwrap().push(info);
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx)
    };
    (result, seen.into_inner().unwrap())
}

fn hash_job(
    fs: &Arc<MockFileSystem>,
    items: Vec<HashTarget>,
    collected: &Arc<Mutex<Vec<FileHashEntry>>>,
) -> FileHashJob {
    hash_job_with_verifier(fs, items, None, collected)
}

fn hash_job_with_verifier(
    fs: &Arc<MockFileSystem>,
    items: Vec<HashTarget>,
    verifier: Option<Arc<dyn SignatureVerifier>>,
    collected: &Arc<Mutex<Vec<FileHashEntry>>>,
) -> FileHashJob {
    FileHashJob {
        items,
        fs: fs.clone(),
        algorithms: HashAlgorithm::ALL.to_vec(),
        verifier,
        collected: collected.clone(),
    }
}

/// 何も変わっていない実体の目印。テストはここからフィールドを 1 つだけずらして
/// 「何を見て検出しているか」を絞り込む。
fn identity_of(file_id: u8) -> FileIdentity {
    FileIdentity {
        volume: 1,
        file_id: [file_id; 16],
        size: 3,
        last_write: 1_000,
        change_time: 2_000,
    }
}

/// 署名検証のスタブ。**どのパスを何回問い合わせたかを記録する**——「検証したつもりで
/// 呼んでいない」経路（キャンセル後、読み取り失敗後）を押さえるのに要る。
///
/// `identities` は `identity()` が返す値を呼ばれた順に配る（前後で違う値を返させて、
/// 検証中の差し替えを再現する）。空なら常に同じ目印を返す。
struct StubVerifier {
    result: Result<SignatureReport, AppError>,
    asked: Mutex<Vec<PathBuf>>,
    identities: Mutex<std::collections::VecDeque<Option<FileIdentity>>>,
}

impl StubVerifier {
    fn trusted() -> Self {
        Self {
            result: Ok(SignatureReport {
                trust: SignatureTrust::Trusted,
                chain: vec!["Contoso Ltd.".to_string()],
                timestamp: None,
                catalog: false,
            }),
            asked: Mutex::new(Vec::new()),
            identities: Mutex::new(std::collections::VecDeque::new()),
        }
    }

    fn failing() -> Self {
        Self {
            result: Err(AppError::Unknown("wintrust boom".to_string().into())),
            asked: Mutex::new(Vec::new()),
            identities: Mutex::new(std::collections::VecDeque::new()),
        }
    }

    /// `identity()` の戻り値を呼ばれる順に仕込む。
    fn returning_identities(self, values: Vec<Option<FileIdentity>>) -> Self {
        *self.identities.lock().unwrap() = values.into();
        self
    }
}

impl SignatureVerifier for StubVerifier {
    fn verify(&self, path: &std::path::Path) -> Result<SignatureReport, AppError> {
        self.asked.lock().unwrap().push(path.to_path_buf());
        match &self.result {
            Ok(report) => Ok(report.clone()),
            Err(e) => Err(AppError::Unknown(e.to_string().into())),
        }
    }

    fn identity(&self, _path: &std::path::Path) -> Option<FileIdentity> {
        self.identities
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Some(identity_of(1)))
    }
}

/// FS の中身を読んで結果を積む。ジョブは読み取り専用なので `Concurrent` レーン。
#[test]
fn hash_job_reads_from_the_file_system_and_collects_results() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(&fs, vec![target("a.bin", 3)], &collected);

    assert_eq!(job.op_type(), file_op::HASH_FILES);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let entries = collected.lock().unwrap().clone();
    assert_eq!(entries.len(), 1);
    let outcome = entries[0].outcome.as_ref().expect("読めるはず");
    assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(ABC_SHA256));
    assert_eq!(outcome.bytes_hashed, 3);
    assert!(!outcome.truncated, "全体を読んだので打ち切りではない");
    assert!(
        fs.get_calls()
            .contains(&CallLog::OpenRead(PathBuf::from(r"C:\work\a.bin"))),
        "FS の open_read を通るべき: {:?}",
        fs.get_calls()
    );
}

/// **1 件読めなくても他を捨てない。** 権限やロックで 1 つ失敗しただけで、他のファイルの
/// 計算結果まで失われてはならない。失敗は握り潰さずエントリに残す。
#[test]
fn one_unreadable_file_does_not_abort_the_batch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // `missing.bin` には read_data を入れない＝モックは NotFound を返す。
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\z.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![
            target("a.bin", 3),
            target("missing.bin", 10),
            target("z.bin", 3),
        ],
        &collected,
    );

    let (result, _) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok(), "1 件の失敗でジョブ全体を失敗にしない");

    let entries = collected.lock().unwrap().clone();
    assert_eq!(entries.len(), 3, "失敗した分も結果として残す");
    assert!(entries[0].outcome.is_ok());
    assert!(entries[1].outcome.is_err(), "読めなかったことが残るべき");
    assert!(
        !entries[1].outcome.as_ref().unwrap_err().is_empty(),
        "理由の文言が空では何が起きたか分からない"
    );
    assert!(
        entries[2].outcome.is_ok(),
        "失敗の後ろの項目も計算されるべき（ここで打ち切っていない）"
    );
}

/// キャンセルはジョブ全体の中断。**「読めなかったファイル」として畳んではいけない**——
/// ユーザーが自分で止めたことが失敗に見える。
#[test]
fn cancellation_aborts_the_job_instead_of_being_recorded_as_a_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\b.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![target("a.bin", 3), target("b.bin", 3)],
        &collected,
    );

    let token = AtomicBool::new(true);
    let (result, _) = run(&job, &token);

    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert!(
        collected.lock().unwrap().is_empty(),
        "キャンセルは失敗エントリを残さない"
    );
}

/// 途中でキャンセルされたら、そこまでの結果は残しつつ以降は読まない。
#[test]
fn cancellation_midway_stops_reading_further_files() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\b.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![target("a.bin", 3), target("b.bin", 3)],
        &collected,
    );

    let token = AtomicBool::new(false);
    // 1 件目を積んだ時点で立てる。ジョブは項目の頭で見るので 2 件目に入る前に抜ける。
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| {
            if info.processed_items >= 1 {
                token.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            seen.lock().unwrap().push(info);
        };
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx)
    };

    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(
        collected.lock().unwrap().len(),
        1,
        "止めるまでに終えた分は残る"
    );
    assert!(
        !fs.get_calls()
            .contains(&CallLog::OpenRead(PathBuf::from(r"C:\work\b.bin"))),
        "キャンセル後のファイルを読んではならない: {:?}",
        fs.get_calls()
    );
}

/// **1 ファイルの読み出し途中で止めたときも、失敗エントリにしない。**
///
/// ループ先頭のチェックで抜ける他のキャンセルと違い、こちらは `hash_stream` の中から
/// `OperationCancelled` が返る経路。畳んでしまうと「計算できませんでした: 操作が
/// キャンセルされました」という行が結果に残り、**最後の 1 件だった場合はジョブが `Ok` で
/// 終わるので結果ダイアログまで開く**（自分で止めたことが読み取り失敗に見える）。
#[test]
fn cancellation_inside_a_single_file_is_not_recorded_as_a_read_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // チャンク（64 KiB）を何度かまたぐ大きさにして、読み出しの途中で止められるようにする。
    let size = 200_000u64;
    fs.set_read_data(PathBuf::from(r"C:\work\big.bin"), vec![b'x'; size as usize]);
    let collected = Arc::new(Mutex::new(Vec::new()));
    // 対象は 1 件だけ。次の項目のループ先頭チェックに助けられない構成にする。
    let job = hash_job(&fs, vec![target("big.bin", size)], &collected);

    let token = AtomicBool::new(false);
    let result = {
        // まだ 1 件も終わっていない（processed_items == 0）のにバイトが進んでいる＝読み出しの
        // 最中。そこで初めて立てる。
        let record = |info: ProgressInfo| {
            if info.processed_items == 0 && info.processed_bytes > 0 {
                token.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx)
    };

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "読み出し途中のキャンセルはジョブ全体の中断として返るべき: {result:?}"
    );
    assert!(
        collected.lock().unwrap().is_empty(),
        "キャンセルを読み取り失敗のエントリとして残してはならない: {:?}",
        collected.lock().unwrap()
    );
}

/// 進捗はジョブ全体のバイト量（`ByteProgressScope::Job`）で報告する。全件のサイズを先に
/// 知れるので、転送速度と残り時間（#904）がそのまま出せる。
#[test]
fn progress_is_reported_as_job_wide_bytes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\b.bin"), b"defgh".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![target("a.bin", 3), target("b.bin", 5)],
        &collected,
    );

    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok());
    assert!(!seen.is_empty());

    for info in &seen {
        assert_eq!(
            info.byte_scope,
            crate::domain::file_system::ByteProgressScope::Job,
            "Item スコープだと複数項目では残り時間を出せない"
        );
        assert_eq!(info.total_items, 2);
        assert_eq!(info.total_bytes, 8, "全件のサイズ合計");
        assert!(
            info.processed_bytes <= info.total_bytes,
            "割合が 100% を超えてはならない: {info:?}"
        );
    }
    let last = seen.last().unwrap();
    assert_eq!(last.processed_items, 2);
    assert_eq!(last.processed_bytes, 8);
    assert_eq!(last.current_item_name, "b.bin");
}

/// 一覧のサイズが実体より小さくても割合が壊れない（分子を総量で止める）。
///
/// 一覧を取ってからファイルが育った・クラウドが概算を返した、で実際に起こる。
#[test]
fn progress_stays_within_bounds_when_the_listed_size_is_stale() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), vec![b'x'; 100]);
    let collected = Arc::new(Mutex::new(Vec::new()));
    // 一覧では 10 バイトだったが実体は 100 バイト。
    let job = hash_job(&fs, vec![target("a.bin", 10)], &collected);

    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok());
    assert!(
        seen.iter().all(|i| i.processed_bytes <= i.total_bytes),
        "進捗が総量を超えている: {seen:?}"
    );
    // 実際に読めた量は結果側が正しく持つ（進捗の丸めは表示だけの話）。
    assert_eq!(
        collected.lock().unwrap()[0]
            .outcome
            .as_ref()
            .unwrap()
            .bytes_hashed,
        100
    );
}

/// 失敗した項目の分も進捗を進める。足さないと割合が総量に届かず、バーが最後まで行かない。
#[test]
fn progress_advances_past_files_that_could_not_be_read() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![target("a.bin", 3), target("missing.bin", 7)],
        &collected,
    );

    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok());
    let last = seen.last().unwrap();
    assert_eq!(last.total_bytes, 10);
    assert_eq!(
        last.processed_bytes, 10,
        "読めなかった分もサイズ分だけ進めないとバーが最後まで行かない"
    );
}

/// 対象が空ならジョブを起こさない（進捗ダイアログだけが開いて閉じるのを避ける）。
#[test]
fn requesting_hashes_for_no_items_does_not_submit_a_job() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let manager = JobManager::new(Arc::new(CapturingFileOperationNotifier::new()));
    let submitted = manager.request_file_hashes(
        vec![],
        fs,
        HashAlgorithm::ALL.to_vec(),
        None,
        Arc::new(Mutex::new(Vec::new())),
    );
    assert!(submitted.is_none());
}

/// 検証器を渡さなければ署名は**未検証**（`None`）のまま。「署名が無い」と言ってはならない。
#[test]
fn without_a_verifier_the_signature_stays_unchecked() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(&fs, vec![target("a.bin", 3)], &collected);

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());
    assert_eq!(collected.lock().unwrap()[0].signature, None);
}

/// 検証器を渡すと、対象のパスで検証され結果がエントリに入る（#1240）。
#[test]
fn a_verifier_is_asked_for_each_readable_target() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\b.bin"), b"xyz".to_vec());
    let verifier = Arc::new(StubVerifier::trusted());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job_with_verifier(
        &fs,
        vec![target("a.bin", 3), target("b.bin", 3)],
        Some(verifier.clone()),
        &collected,
    );

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    assert_eq!(
        *verifier.asked.lock().unwrap(),
        vec![
            PathBuf::from(r"C:\work\a.bin"),
            PathBuf::from(r"C:\work\b.bin")
        ],
        "対象そのもののパスで問い合わせるべき"
    );
    let entries = collected.lock().unwrap().clone();
    assert_eq!(
        entries[0]
            .signature
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .trust,
        SignatureTrust::Trusted
    );
}

/// **署名の検証に失敗してもバッチを捨てない。** ハッシュ側と同じ原則で、理由を持ったまま
/// 結果を返す（ハッシュは計算できているのに全部消えるのが最悪）。
#[test]
fn a_failing_verifier_does_not_abort_the_batch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job_with_verifier(
        &fs,
        vec![target("a.bin", 3)],
        Some(Arc::new(StubVerifier::failing())),
        &collected,
    );

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());
    let entries = collected.lock().unwrap().clone();
    assert_eq!(
        entries[0]
            .outcome
            .as_ref()
            .unwrap()
            .get(HashAlgorithm::Sha256),
        Some(ABC_SHA256),
        "署名が見られなくてもハッシュは残る"
    );
    let message = entries[0]
        .signature
        .as_ref()
        .expect("検証を試みた記録は残るべき")
        .as_ref()
        .expect_err("失敗として残るべき");
    assert!(message.contains("wintrust boom"), "実際: {message}");
}

/// 1 件を検証し、集まったエントリを返す。
fn run_with_verifier(verifier: Arc<StubVerifier>) -> FileHashEntry {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job_with_verifier(&fs, vec![target("a.bin", 3)], Some(verifier), &collected);

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());
    let entry = collected.lock().unwrap()[0].clone();
    drop(collected);
    entry
}

/// **ハッシュと署名は同じ実体のものでなければならない。** 両者は別々にファイルを開くので、
/// その間に差し替えられると「旧内容のハッシュ」と「新内容の署名は有効」が同じ行に並ぶ。
/// 検出したら**どちらの結果も出さない**（片方だけ残すと、残した側が確かめ済みに見える）。
///
/// **差し替えはサイズと更新日時を保ったまま行える**（同じ長さのファイルを置いて時刻を書き戻す。
/// 時刻を保存するコピーでも起こる）。この 2 つだけを見ていると素通りするので、ここでは
/// **ファイル ID だけが違う**目印を前後で返させる。
#[test]
fn a_replacement_with_the_same_size_and_timestamp_still_invalidates_the_entry() {
    let before = identity_of(1);
    let after = identity_of(2);
    assert_eq!(
        (before.size, before.last_write, before.change_time),
        (after.size, after.last_write, after.change_time),
        "この test の前提——サイズも更新日時も変更時刻も同じでなければ意味がない"
    );

    let entry = run_with_verifier(Arc::new(
        StubVerifier::trusted().returning_identities(vec![Some(before), Some(after)]),
    ));

    assert!(
        entry.outcome.is_err(),
        "実体が変わったのにハッシュを結果として出してはならない"
    );
    assert_eq!(
        entry.signature, None,
        "署名だけ残すと、そちらが確かめ済みに見える"
    );
}

/// 中身を上書きして更新日時を書き戻す（＝ファイル ID は変わらない）場合は、**変更時刻**が
/// 進むことで捕まる。
#[test]
fn an_in_place_overwrite_with_a_restored_timestamp_is_detected() {
    let before = identity_of(1);
    let after = FileIdentity {
        change_time: before.change_time + 1,
        ..before
    };

    let entry = run_with_verifier(Arc::new(
        StubVerifier::trusted().returning_identities(vec![Some(before), Some(after)]),
    ));

    assert!(entry.outcome.is_err());
    assert_eq!(entry.signature, None);
}

/// **目印を撮れなかったら「変わっていない」ではなく「確かめられない」。**
/// `None == None` を一致として通すと、消えたファイルや権限の変化を黙って素通りさせる。
#[test]
fn an_unobtainable_identity_is_treated_as_inconclusive() {
    for identities in [
        vec![None, None],
        vec![Some(identity_of(1)), None],
        vec![None, Some(identity_of(1))],
    ] {
        let entry = run_with_verifier(Arc::new(
            StubVerifier::trusted().returning_identities(identities.clone()),
        ));
        assert!(
            entry.outcome.is_err(),
            "目印が {identities:?} のとき確かめられたことにしてはならない"
        );
        assert_eq!(entry.signature, None);
    }
}

/// 実体が変わっていなければ、当然どちらの結果もそのまま残る（過剰検出の回帰止め）。
#[test]
fn an_unchanged_file_keeps_both_results() {
    let entry = run_with_verifier(Arc::new(StubVerifier::trusted()));

    assert_eq!(
        entry.outcome.as_ref().unwrap().get(HashAlgorithm::Sha256),
        Some(ABC_SHA256)
    );
    assert!(entry.signature.is_some());
}

/// **読めなかったファイルには署名検証を掛けない。** 同じ理由で `WinVerifyTrust` も失敗し、
/// 1 ファイルの行に理由の違う失敗が 2 つ並ぶだけになる。
#[test]
fn an_unreadable_file_is_not_asked_for_its_signature() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let verifier = Arc::new(StubVerifier::trusted());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job_with_verifier(
        &fs,
        vec![target("missing.bin", 7)],
        Some(verifier.clone()),
        &collected,
    );

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());
    assert!(
        verifier.asked.lock().unwrap().is_empty(),
        "読めなかった相手に署名を問い合わせるべきでない"
    );
    assert_eq!(collected.lock().unwrap()[0].signature, None);
}
