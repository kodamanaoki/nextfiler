//! 本体バイトを持たない項目を**変換して書き出す**コピー（#1874）。
//!
//! Google Drive のネイティブ形式は `?alt=media` が 403 を返し（#1868）、`export` で別の形式へ
//! 変換して初めて外へ運べる。変換すると**宛先の名前・分母・出所の扱い**が同時に変わるので、
//! ここでは `cross_fs_copy_items` がその 3 つを取り違えないことを固定する。
//!
//! # 出所のモックが `open_read` を拒む形にしてある理由
//!
//! `open_read` へ落ちる実装（＝変換の判定を落とした変異）は、**そこで初めて失敗する**。
//! モックが素直に読めてしまうと、変換されないまま拡張子の無い名前でコピーが成功し、
//! 「名前だけ違う」形の緑になる。実際の Drive と同じく**読めない**ことにしておくと、
//! 判定を落とした変異はエラーで落ちる。

use super::super::{FileJob, ItemOutcomeKind, JobContext, MoveJob, cross_fs_copy_items};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ExportPlan, ExportableFileSystem, FileItem, FileSystem, ItemSubkind, ProgressInfo,
    TransferSource, WritableFileSystem,
};
use crate::domain::google_export::{
    DocumentFormat, GoogleExportFormats, GoogleNativeKind, SpreadsheetFormat,
};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::file_system_mock::CallLog;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 一覧が返す `size`。**本体バイトの量ではない**（実測 2026-08-26 の document の値）。
/// 書き出した実バイト数（[`EXPORTED`] の長さ）とは桁が違う。
const LISTING_SIZE: u64 = 25_403;

/// `export` が返す本体。
const EXPORTED: &[u8] = b"PK\x03\x04 exported docx bytes";

/// ネイティブ形式 1 件の仕込み: `(種別, 書き出した本体, `Content-Length` を名乗るか)`。
type NativeItem = (GoogleNativeKind, Vec<u8>, bool);

/// Google Drive 相当の**出所** FS。ネイティブ形式は `open_read` で読めず、`export` でだけ運べる。
struct DriveMockFs {
    inner: Arc<MockFileSystem>,
    natives: Mutex<HashMap<PathBuf, NativeItem>>,
    /// `open_export` が受け取った `(パス, 要求した形式)`。
    exports: Mutex<Vec<(PathBuf, String)>>,
    /// 書き出し形式の選択（#1885）。実装では `ExportFormatCell` から読む値に当たる。
    formats: GoogleExportFormats,
}

impl DriveMockFs {
    fn new(inner: Arc<MockFileSystem>) -> Self {
        Self {
            inner,
            natives: Mutex::new(HashMap::new()),
            exports: Mutex::new(Vec::new()),
            formats: GoogleExportFormats::default(),
        }
    }

    /// 書き出し形式の選択を差し替える（#1885）。
    fn with_formats(mut self, formats: GoogleExportFormats) -> Self {
        self.formats = formats;
        self
    }

    /// `path` をネイティブ形式にする。`open_read` は拒み、`export` は `body` を返す。
    fn with_native(self, path: &str, kind: GoogleNativeKind, body: &[u8]) -> Self {
        self.add_native(path, kind, body, true);
        self
    }

    /// `Content-Length` を名乗らない（チャンク転送）版。
    fn with_native_of_unknown_length(
        self,
        path: &str,
        kind: GoogleNativeKind,
        body: &[u8],
    ) -> Self {
        self.add_native(path, kind, body, false);
        self
    }

    fn add_native(&self, path: &str, kind: GoogleNativeKind, body: &[u8], known_length: bool) {
        let path = PathBuf::from(path);
        // 実 Drive と同じく本体バイトは読めない（#1868）。
        self.inner.set_open_read_unsupported(path.clone());
        self.natives
            .lock()
            .unwrap()
            .insert(path, (kind, body.to_vec(), known_length));
    }

    fn native(&self, path: &Path) -> Option<NativeItem> {
        self.natives.lock().unwrap().get(path).cloned()
    }

    fn exported(&self) -> Vec<(PathBuf, String)> {
        self.exports.lock().unwrap().clone()
    }
}

impl FileSystem for DriveMockFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }

    /// 一覧が運ぶのは**細分種別と、当てにならない `size`**（#1874）。実 Drive がそうなっている。
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        let mut item = self.inner.get_item(path)?;
        if let Some((kind, _, _)) = self.native(path) {
            item.subkind = Some(ItemSubkind::GoogleNative(kind));
            item.size = LISTING_SIZE;
        }
        Ok(item)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }

    fn as_exportable(&self) -> Option<&dyn ExportableFileSystem> {
        Some(self)
    }

    /// 書き込み（Move の出所削除）は内側のモックに委ねる。`MoveJob` を 1 本回すテストが、出所
    /// 削除まで本物の経路を通るために要る。
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.inner.as_writable()
    }

    /// 能力を基底へ委譲する FS は同一性判定でも基底を名乗る（#1763 のガードテスト）。
    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        Some(self.inner.as_ref())
    }
}

impl ExportableFileSystem for DriveMockFs {
    /// 名前の作り方は実装と同じ単一ソース（`GoogleNativeKind::plan`）を通す。ここで別の綴りを
    /// 組むと、拡張子の規則を壊す変異がテストの側でも一緒に変わって素通りする。
    fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
        match subkind {
            Some(ItemSubkind::GoogleNative(kind)) => Some(kind.plan(name, self.formats)),
            _ => None,
        }
    }

    fn open_export(
        &self,
        path: &Path,
        plan: &ExportPlan,
    ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError> {
        self.exports
            .lock()
            .unwrap()
            .push((path.to_path_buf(), plan.mime_type.to_string()));
        let (_, body, known_length) = self
            .native(path)
            .expect("計画が立った項目は必ず書き出せること（宣言と実装は対）");
        let len = known_length.then_some(body.len() as u64);
        Ok((Box::new(std::io::Cursor::new(body)), len))
    }
}

fn no_op_progress(_: ProgressInfo) {}

/// 進捗の分母だけを集める。
fn totals(log: &Arc<Mutex<Vec<u64>>>) -> Vec<u64> {
    log.lock().unwrap().clone()
}

struct CopyRun {
    outcomes: Vec<super::super::ItemOutcome>,
    result: Result<(), AppError>,
    dest_calls: Vec<CallLog>,
    dest: Arc<MockFileSystem>,
    src: Arc<DriveMockFs>,
}

/// 出所（Drive 相当）から宛先（パスベース）へ 1 回コピーする。
fn run_copy(src: DriveMockFs, dest: Arc<MockFileSystem>, choice: OverwriteChoice) -> CopyRun {
    run_copy_watching_progress(src, dest, choice, &no_op_progress)
}

fn run_copy_watching_progress(
    src: DriveMockFs,
    dest: Arc<MockFileSystem>,
    choice: OverwriteChoice,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
) -> CopyRun {
    let src = Arc::new(src);
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://DOC")],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    CopyRun {
        outcomes,
        result,
        dest_calls: dest.get_calls(),
        dest,
        src,
    }
}

/// 出所を「メモ」という名の Google ドキュメントにした FS。
fn drive_with_a_document() -> DriveMockFs {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC"]));
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "メモ");
    DriveMockFs::new(inner).with_native("gdrive://DOC", GoogleNativeKind::Document, EXPORTED)
}

/// **宛先には拡張子の付いた名前で、書き出した本体が置かれる**（#1874）。
///
/// 変換の判定を落とすと `open_read` の 403 で落ちる。名前だけ落とすと、ここの等値が
/// `C:\dest\メモ` を見つけて落ちる。
#[test]
fn a_native_item_lands_under_a_name_with_the_extension() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy(drive_with_a_document(), dest, OverwriteChoice::Overwrite);

    assert!(run.result.is_ok(), "書き出せるはず: {:?}", run.result);
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.docx")),
        Some(EXPORTED.to_vec()),
        "書き出した本体が拡張子付きの名前で置かれること"
    );
    assert_eq!(
        run.src.exported(),
        vec![(
            PathBuf::from("gdrive://DOC"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document".to_string()
        )],
        "要求した形式が宛先の拡張子と対であること"
    );
}

/// **宛先の実バイト数は `export` の応答から採る。一覧の `size` は分母にしない**（#1874）。
///
/// 一覧の値（25,403）を使うと、14 バイトの書き出しでバーが最初の 1 チャンクで振り切れる。
/// サイズヒントも同じ値で、こちらは宛先がクラウドのとき `Content-Range` の総量になる
/// ——嘘の総量はアップロードそのものを失敗させる。
#[test]
fn the_denominator_and_the_size_hint_come_from_the_export_not_the_listing() {
    let totals_log: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = totals_log.clone();
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy_watching_progress(
        drive_with_a_document(),
        dest,
        OverwriteChoice::Overwrite,
        &move |info: ProgressInfo| sink.lock().unwrap().push(info.total_bytes),
    );

    assert!(run.result.is_ok());
    let seen = totals(&totals_log);
    assert!(
        !seen.contains(&LISTING_SIZE),
        "一覧の size を分母にしてはならない; got: {seen:?}"
    );
    assert!(
        seen.contains(&(EXPORTED.len() as u64)),
        "書き出した実バイト数が分母になること; got: {seen:?}"
    );

    let hints: Vec<Option<u64>> = run
        .dest_calls
        .iter()
        .filter_map(|c| match c {
            CallLog::OpenWrite(_, hint) => Some(*hint),
            _ => None,
        })
        .collect();
    assert_eq!(
        hints,
        vec![Some(EXPORTED.len() as u64)],
        "サイズヒントも書き出した実バイト数であること"
    );
}

/// **長さを名乗らない応答では「不明」を渡す。推測した値で埋めない**（#1874）。
///
/// `Content-Length` の無いチャンク転送でも運べること自体と、そこへ一覧の `size` を
/// 埋め戻す実装になっていないことを同時に見る。
#[test]
fn an_export_without_a_length_is_carried_with_an_unknown_size() {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC"]));
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "メモ");
    let src = DriveMockFs::new(inner).with_native_of_unknown_length(
        "gdrive://DOC",
        GoogleNativeKind::Document,
        EXPORTED,
    );
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy(src, dest, OverwriteChoice::Overwrite);

    assert!(
        run.result.is_ok(),
        "長さ不明でも運べること: {:?}",
        run.result
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.docx")),
        Some(EXPORTED.to_vec())
    );
    let hints: Vec<Option<u64>> = run
        .dest_calls
        .iter()
        .filter_map(|c| match c {
            CallLog::OpenWrite(_, hint) => Some(*hint),
            _ => None,
        })
        .collect();
    assert_eq!(hints, vec![None], "名乗っていない長さを埋めないこと");
}

/// **衝突は書き出し後の名前で見る**（#1874）。
///
/// 宛先に既に `メモ.docx` が在るのに元の名前（`メモ`）で照会すると、衝突として拾えないまま
/// **確認を出さずに上書き**する。ここは「スキップ」を選ばせて、既存の中身が残ることで見る
/// ——`Skipped` という結果だけを見ると、そもそも書き込みに失敗しただけの実装と区別できない。
#[test]
fn the_conflict_is_detected_against_the_exported_name() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\メモ.docx"]));
    let run = run_copy(drive_with_a_document(), dest, OverwriteChoice::Skip);

    assert!(run.result.is_ok());
    assert!(
        matches!(run.outcomes[0].kind, ItemOutcomeKind::Skipped),
        "既存の `メモ.docx` と衝突してスキップされること; got: {:?}",
        run.outcomes[0].kind
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.docx")),
        None,
        "スキップしたのに書き込んではならない"
    );
}

/// **フラット id の宛先でも、照会するのは書き出し後の名前**（#1874 / #774）。
///
/// 上のテストはパスベースの宛先で、衝突は合成パスの `exists` で拾われる。**フラット id 系
/// （Box / Google Drive）はそこを通らない**——合成パスが有効な id にならないので、
/// `resolve_existing(dir, 名前)` で名前照合する。守っている窓が別なので、対で見ないと
/// 「宛先がクラウドのときだけ確認を出さずに上書きする」が残る（#1871 で学んだ形）。
#[test]
fn a_flat_id_destination_also_resolves_the_exported_name() {
    let dest = Arc::new(
        MockFileSystem::new(vec!["ROOT"]).with_flat_id_children("ROOT", vec!["メモ.docx"]),
    );
    let src = Arc::new(drive_with_a_document());
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://DOC")],
        None,
        None,
        src_fs,
        PathBuf::from("ROOT"),
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_ok(), "{result:?}");
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Skipped),
        "既存の `メモ.docx` を名前照合で見つけてスキップすること; got: {:?}",
        outcomes[0].kind
    );
    assert!(
        dest.get_calls()
            .iter()
            .all(|c| !matches!(c, CallLog::CreateFile(..))),
        "スキップしたのに器を作ってはならない; got: {:?}",
        dest.get_calls()
    );
}

/// **「両方残す」の採番も書き出し後の名前に効く**（#1874 / #801）。
///
/// 元の名前で採番すると `メモ~1`（拡張子なし）になり、書き出した docx が開けない名前で
/// 残る。`resolve_duplicate_name` は拡張子の手前に採番するので、対で正しければ
/// `メモ~1.docx` になる。
#[test]
fn keep_both_numbers_the_exported_name_before_its_extension() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\メモ.docx"]));
    let run = run_copy(drive_with_a_document(), dest, OverwriteChoice::KeepBoth);

    assert!(run.result.is_ok(), "採番して書けるはず: {:?}", run.result);
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ~1.docx")),
        Some(EXPORTED.to_vec()),
        "採番は拡張子の手前に入ること"
    );
}

/// **変換した項目は `Converted`＝ Move が出所を消さない**（#1874）。
///
/// 書き出した `.docx` は Drive のネイティブ文書と同一物ではない（コメント・変更履歴・
/// 共同編集の状態が落ちる）。`Copied` を返すと `MoveJob` が出所を削除し、それらは復元できない。
///
/// **`CopiedPartial` に畳まない**（PR#1884 レビュー P2）。あちらは Move の出所削除を抑えると
/// 同時に **Undo の記録からも宛先を落とす**ので、安全に取り消せる Copy まで取り消せなくなる。
/// 抑止したいのは前者だけなので、結果の種別を分ける。
#[test]
fn a_converted_item_is_reported_as_converted_so_move_keeps_the_source() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy(drive_with_a_document(), dest, OverwriteChoice::Overwrite);

    match &run.outcomes[0].kind {
        ItemOutcomeKind::Converted { dest } => assert_eq!(
            dest,
            &PathBuf::from("C:\\dest\\メモ.docx"),
            "宛先は書き出したファイル（Undo がこれを消せる）"
        ),
        other => panic!("変換した項目は Converted であること; got: {other:?}"),
    }
}

/// **変換した項目の宛先は Undo の記録に残る**（PR#1884 レビュー P2）。
///
/// 上の `Converted` を `CopiedPartial` に畳んでいた頃、`TransferUndoAccumulator::add_streaming`
/// は `CopiedPartial` の `dest` を捨てて `clean = false` にしていた。結果、**正常に作られた
/// `.docx` が Copy の Undo から落ちて**、Issue が考慮対象に挙げた「コピーの取り消し＝変換結果の
/// 削除」ができなくなっていた。抑止したいのは Move の出所削除だけで、Copy の取り消しではない。
#[test]
fn a_converted_copy_is_still_recorded_for_undo() {
    use crate::application::job_manager::ItemOutcome;

    let converted = ItemOutcome {
        src: PathBuf::from("gdrive://DOC"),
        kind: ItemOutcomeKind::Converted {
            dest: PathBuf::from("C:\\dest\\メモ.docx"),
        },
        descendants: Vec::new(),
    };
    let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["gdrive://DOC"]));
    let (items, clean) = super::super::jobs::undo_accumulation_for_test(&src_fs, &[converted]);
    assert_eq!(
        items,
        vec![(
            PathBuf::from("gdrive://DOC"),
            PathBuf::from("C:\\dest\\メモ.docx")
        )],
        "作った `.docx` を Undo が消せるよう宛先を記録すること"
    );
    assert!(
        clean,
        "変換したコピーは運び残しが無い＝可逆。ここで clean を落とすと Undo 対象外になる"
    );
}

/// **Move は変換した項目の出所を削除しない**（#1874 / PR#1884 レビュー P1）。
///
/// 結果の種別を分けただけでは足りない——`MoveJob` が `Converted` を「消してよい」側へ
/// 数えたらデータ損失になる。Drive の削除はごみ箱を経由しないので復元できない。
///
/// **そのまま運んだ項目は従来どおり消す**ことも同じテストで見る。片側だけだと
/// 「全部消さない」実装（＝移動が移動でなくなる）が緑になる。
#[test]
fn move_deletes_only_the_sources_it_carried_as_is() {
    use crate::application::job_manager::ItemOutcome;

    let outcomes = vec![
        ItemOutcome {
            src: PathBuf::from("gdrive://DOC"),
            kind: ItemOutcomeKind::Converted {
                dest: PathBuf::from("C:\\dest\\メモ.docx"),
            },
            descendants: Vec::new(),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://BIN"),
            kind: ItemOutcomeKind::Copied {
                dest: PathBuf::from("C:\\dest\\写真.jpg"),
            },
            descendants: Vec::new(),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://DIR"),
            kind: ItemOutcomeKind::CopiedPartial {
                dest: PathBuf::from("C:\\dest\\フォルダー"),
            },
            descendants: Vec::new(),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://SKIP"),
            kind: ItemOutcomeKind::Skipped,
            descendants: Vec::new(),
        },
    ];

    assert_eq!(
        super::super::jobs::sources_safe_to_delete_for_test(outcomes),
        vec![PathBuf::from("gdrive://BIN")],
        "変換した出所は消さない／そのまま運んだ出所は消す"
    );
}

/// Move で出所が残る項目のうち、削除を試みる前から分かっているのは `Converted` だけ（#2543）。
///
/// [`move_deletes_only_the_sources_it_carried_as_is`] と同じ 4 件で、答えが対になる。
/// 落ちる条件: `Copied` や `CopiedPartial` を残存に数える（消した項目の配下のタグが写しになる／
/// 未コピーの項目を残存扱いにする）／`Converted` を数えない（出所が残るのに頂点のタグが剥がれる）。
#[test]
fn converted_sources_are_marked_retained_and_copied_ones_are_not() {
    use crate::application::job_manager::ItemOutcome;

    let outcomes = vec![
        ItemOutcome {
            src: PathBuf::from("gdrive://DOC"),
            kind: ItemOutcomeKind::Converted {
                dest: PathBuf::from("C:\\dest\\メモ.docx"),
            },
            descendants: Vec::new(),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://BIN"),
            kind: ItemOutcomeKind::Copied {
                dest: PathBuf::from("C:\\dest\\写真.jpg"),
            },
            descendants: Vec::new(),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://DIR"),
            kind: ItemOutcomeKind::CopiedPartial {
                dest: PathBuf::from("C:\\dest\\フォルダー"),
            },
            descendants: Vec::new(),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://SKIP"),
            kind: ItemOutcomeKind::Skipped,
            descendants: Vec::new(),
        },
    ];

    assert_eq!(
        super::super::jobs::sources_kept_by_conversion_for_test(&outcomes),
        vec![PathBuf::from("gdrive://DOC")],
        "変換した出所だけが残存／そのまま運んだ・運び残した・スキップは数えない"
    );
}

/// **`MoveJob` は変換した項目の出所だけを「残った」と記録し、そのまま運んだ項目は消す**（#2543）。
///
/// `sources_kept_by_conversion` の写像をジョブの中で実際に呼んでいることを固定する。純関数のテスト
/// （上）だけだと、呼び出しが消えても緑のまま——そのとき Google ドキュメントを含む移動は成功経路で
/// 可逆 Move として積まれ（Undo が `.docx` をまだ在る出所の隣へ戻す）、変換した頂点のタグは剥がれる。
///
/// 落ちる条件: `Converted` を残存に印付けない／そのまま運んだ `BIN` まで残存に入れる／`BIN` を
/// 消さない。
#[test]
fn a_move_with_a_converted_item_marks_only_that_source_retained() {
    let doc = PathBuf::from("gdrive://DOC");
    let bin = PathBuf::from("gdrive://BIN");
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC", "gdrive://BIN"]));
    inner.set_item_name(doc.clone(), "メモ");
    inner.set_item_name(bin.clone(), "写真.jpg");
    inner.set_read_data(bin.clone(), b"jpeg".to_vec());
    let src = Arc::new(DriveMockFs::new(inner.clone()).with_native(
        "gdrive://DOC",
        GoogleNativeKind::Document,
        EXPORTED,
    ));
    let src_fs: Arc<dyn FileSystem> = src;
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let items = [(doc.clone(), "メモ"), (bin.clone(), "写真.jpg")]
        .into_iter()
        .map(|(path, name)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path,
            name: name.to_string(),
            fs: src_fs.clone(),
            rel_dir: Vec::new(),
        })
        .collect();
    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &no_op_progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let undo = ctx
        .transfer_undo
        .borrow_mut()
        .take()
        .expect("transfer_undo は載る");

    assert!(res.is_ok(), "変換は失敗ではない: {res:?}");
    assert_eq!(
        undo.retained_sources
            .iter()
            .map(|(_, p)| p.clone())
            .collect::<Vec<_>>(),
        vec![doc],
        "変換した出所だけが残存（そのまま運んだ BIN は入らない）"
    );
    assert!(
        undo.retained_sources.iter().all(|(fs, _)| {
            crate::domain::file_system::is_same_filesystem(fs.0.as_ref(), src_fs.as_ref())
        }),
        "鍵には出所 FS が付く"
    );
    assert!(
        undo.move_source_retained,
        "出所が 1 件でも残れば、可逆 Move を抑える印が立つ"
    );
    assert!(
        inner.get_calls().contains(&CallLog::DeleteItems(vec![bin])),
        "そのまま運んだ BIN だけが出所から消える: {:?}",
        inner.get_calls()
    );
}

/// **運び残しと変換が混ざったら `CopiedPartial`**（PR#1884 レビュー P2）。
///
/// 変換だけを理由に `Converted` へ倒すと、競合スキップが残る木まで「全部運んだ」と記録される。
/// 制約の強いほうが勝つ。
#[test]
fn a_skipped_descendant_outranks_a_conversion() {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DIR"]));
    inner.mark_as_dir(PathBuf::from("gdrive://DIR"));
    inner.set_item_name(PathBuf::from("gdrive://DIR"), "フォルダー");
    inner.set_directory_listing(
        PathBuf::from("gdrive://DIR"),
        vec![
            FileItem::new(
                "メモ".to_string(),
                PathBuf::from("gdrive://DOC"),
                crate::domain::FileType::File,
                LISTING_SIZE,
                None,
                0,
            ),
            FileItem::new(
                "写真.jpg".to_string(),
                PathBuf::from("gdrive://BIN"),
                crate::domain::FileType::File,
                10,
                None,
                0,
            ),
        ],
    );
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "メモ");
    inner.set_item_name(PathBuf::from("gdrive://BIN"), "写真.jpg");
    inner.set_read_data(PathBuf::from("gdrive://BIN"), b"jpeg".to_vec());
    let src = Arc::new(DriveMockFs::new(inner).with_native(
        "gdrive://DOC",
        GoogleNativeKind::Document,
        EXPORTED,
    ));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    // 宛先に `写真.jpg` が居る＝スキップを選ばせて運び残しを作る。
    let dest = Arc::new(MockFileSystem::new(vec![
        "C:\\dest",
        "C:\\dest\\フォルダー",
        "C:\\dest\\フォルダー\\写真.jpg",
    ]));
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://DIR")],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_ok(), "{result:?}");
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::CopiedPartial { .. }),
        "運び残しがあるなら変換より優先して CopiedPartial であること; got: {:?}",
        outcomes[0].kind
    );
}

/// **そのまま運べた項目は従来どおり `Copied`**（#1874）。
///
/// 上の規則を「常に `CopiedPartial`」で満たす変異を落とす。これが緑のままだと、Drive 以外の
/// ふつうのコピーでも Move が出所を消さなくなる——移動が移動でなくなる。
#[test]
fn an_item_carried_as_is_stays_a_full_copy() {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://BIN"]));
    inner.set_item_name(PathBuf::from("gdrive://BIN"), "写真.jpg");
    inner.set_read_data(PathBuf::from("gdrive://BIN"), b"jpeg bytes".to_vec());
    let src = Arc::new(DriveMockFs::new(inner));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://BIN")],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_ok(), "通常のファイルは運べるはず: {result:?}");
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Copied { .. }),
        "変換していない項目は Copied のままであること; got: {:?}",
        outcomes[0].kind
    );
    assert!(
        src.exported().is_empty(),
        "通常のファイルへ export を撃ってはならない"
    );
    assert_eq!(
        dest.get_write_data(Path::new("C:\\dest\\写真.jpg")),
        Some(b"jpeg bytes".to_vec()),
        "名前も中身もそのまま"
    );
}

// ─── 形式の選択（#1885）──────────────────────────────────────────────────

/// 出所を「メモ」という名の Google ドキュメントにし、**形式の選択を差し替えた** FS。
fn drive_with_a_document_using(formats: GoogleExportFormats) -> DriveMockFs {
    drive_with_a_document().with_formats(formats)
}

/// ドキュメントだけ PDF へ、他は既定のままにした選択。
fn documents_as_pdf() -> GoogleExportFormats {
    GoogleExportFormats {
        document: DocumentFormat::Pdf,
        ..GoogleExportFormats::default()
    }
}

/// **設定した形式が、宛先の名前と撃つ `mimeType` の両方へ同時に効く**（#1885）。
///
/// 片方にしか効かない実装は、中身が PDF なのに `.docx` を名乗るファイル（あるいはその逆）を
/// 宛先に残したうえで、コピーを成功として報告する——利用者から見て「開けないファイル」に
/// しかならない。#1874 が固定値で守っていた対を、選択が入っても保つことを見る。
#[test]
fn the_configured_format_changes_both_the_destination_name_and_the_requested_mime() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy(
        drive_with_a_document_using(documents_as_pdf()),
        dest,
        OverwriteChoice::Overwrite,
    );

    assert!(run.result.is_ok(), "書き出せるはず: {:?}", run.result);
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.pdf")),
        Some(EXPORTED.to_vec()),
        "選んだ形式の拡張子で置かれること"
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.docx")),
        None,
        "既定の拡張子で置いてはならない"
    );
    assert_eq!(
        run.src.exported(),
        vec![(PathBuf::from("gdrive://DOC"), "application/pdf".to_string())],
        "撃つ形式も選択に従うこと"
    );
}

/// **種別ごとに別の選択が効く**（#1885）。
///
/// 4 つの種別が 1 つの設定を共有していると、スプレッドシートを CSV にしたときドキュメントまで
/// 巻き添えになる（あるいは種別を取り違えて `.csv` の docx が出る）。選択は種別ごとに独立で、
/// **その種別の enum からしか引かない**ことをここで押さえる。
#[test]
fn each_kind_reads_its_own_selection() {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC"]));
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "集計");
    let src = DriveMockFs::new(inner)
        .with_native("gdrive://DOC", GoogleNativeKind::Spreadsheet, EXPORTED)
        // ドキュメントは PDF、スプレッドシートは CSV。引くべきは後者だけ。
        .with_formats(GoogleExportFormats {
            document: DocumentFormat::Pdf,
            spreadsheet: SpreadsheetFormat::Csv,
            ..GoogleExportFormats::default()
        });
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy(src, dest, OverwriteChoice::Overwrite);

    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\集計.csv")),
        Some(EXPORTED.to_vec()),
        "スプレッドシートは spreadsheet の選択に従うこと"
    );
    assert_eq!(
        run.src.exported(),
        vec![(PathBuf::from("gdrive://DOC"), "text/csv".to_string())],
        "ドキュメントの選択（PDF）を持ち込まないこと"
    );
}

/// **衝突は「選んだ形式で書き出した名前」で見る（パスベースの宛先）**（#1885 / #1874）。
///
/// 選択を反映しないまま既定の `メモ.docx` で照会すると、宛先に既に `メモ.pdf` が在っても
/// 衝突として拾えず、**確認を出さないまま上書き**する。#1874 が既定の名前について守っていた
/// 不変条件は、名前が設定で動くようになった今も同じ場所で成り立たなければならない。
#[test]
fn the_conflict_is_detected_against_the_configured_name_on_a_path_destination() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\メモ.pdf"]));
    let run = run_copy(
        drive_with_a_document_using(documents_as_pdf()),
        dest,
        OverwriteChoice::Skip,
    );

    assert!(run.result.is_ok());
    assert!(
        matches!(run.outcomes[0].kind, ItemOutcomeKind::Skipped),
        "既存の `メモ.pdf` と衝突してスキップされること; got: {:?}",
        run.outcomes[0].kind
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.pdf")),
        None,
        "スキップしたのに書き込んではならない"
    );
}

/// **フラット id の宛先でも、照会するのは「選んだ形式で書き出した名前」**（#1885 / #1874）。
///
/// 上のテストはパスベースの宛先で、衝突は合成パスの `exists` が拾う。フラット id 系
/// （Box / Google Drive）はそこを通らず `resolve_existing(dir, 名前)` で名前照合する
/// ——**守っている窓が別**なので、対で見ないと「宛先がクラウドのときだけ、設定した形式で
/// 確認を出さずに上書きする」が残る。#1874 では実際に片方だけの検査が変異を素通りさせた。
#[test]
fn the_conflict_is_detected_against_the_configured_name_on_a_flat_id_destination() {
    let dest =
        Arc::new(MockFileSystem::new(vec!["ROOT"]).with_flat_id_children("ROOT", vec!["メモ.pdf"]));
    let src = Arc::new(drive_with_a_document_using(documents_as_pdf()));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://DOC")],
        None,
        None,
        src_fs,
        PathBuf::from("ROOT"),
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_ok(), "{result:?}");
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Skipped),
        "既存の `メモ.pdf` を名前照合で見つけてスキップすること; got: {:?}",
        outcomes[0].kind
    );
    assert!(
        dest.get_calls()
            .iter()
            .all(|c| !matches!(c, CallLog::CreateFile(..))),
        "スキップしたのに器を作ってはならない; got: {:?}",
        dest.get_calls()
    );
}

/// **「両方残す」の採番も、選んだ形式の拡張子の手前に入る**（#1885 / #801）。
///
/// 採番だけが既定の拡張子を見ていると `メモ~1.docx` が出て、中身は PDF なのに Word の名前を
/// 持つファイルが残る。書き出し後の名前を 1 か所から出していれば起こり得ない。
#[test]
fn keep_both_numbers_the_configured_name_before_its_extension() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\メモ.pdf"]));
    let run = run_copy(
        drive_with_a_document_using(documents_as_pdf()),
        dest,
        OverwriteChoice::KeepBoth,
    );

    assert!(run.result.is_ok(), "採番して書けるはず: {:?}", run.result);
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ~1.pdf")),
        Some(EXPORTED.to_vec()),
        "採番は選んだ形式の拡張子の手前に入ること"
    );
}

/// **変換して書き出した項目は、コピー後の検証の対象に積まれない**（#1387）。
///
/// 書き出した `.docx` は出所のバイト列と比べられない。積むと、検証が必ず「不一致」を
/// 報せる。変換の項目も積む変異で落ちる。そのまま運んだ項目は積まれる（空にする変異との区別）。
#[test]
fn streaming_copy_does_not_collect_converted_items() {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC", "gdrive://BIN"]));
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "メモ");
    inner.set_item_name(PathBuf::from("gdrive://BIN"), "写真.jpg");
    inner.set_read_data(PathBuf::from("gdrive://BIN"), b"jpeg".to_vec());
    let src = Arc::new(DriveMockFs::new(inner).with_native(
        "gdrive://DOC",
        GoogleNativeKind::Document,
        EXPORTED,
    ));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let cell = std::cell::RefCell::new(Vec::new());
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://DOC"), PathBuf::from("gdrive://BIN")],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        Some(&cell),
    );
    assert!(result.is_ok(), "{result:?}");

    let pairs = cell.into_inner();
    assert_eq!(pairs.len(), 1, "運んだ BIN だけが積まれる: {pairs:?}");
    assert_eq!(pairs[0].src, PathBuf::from("gdrive://BIN"));
    assert_eq!(pairs[0].dest, PathBuf::from("C:\\dest\\写真.jpg"));
}
