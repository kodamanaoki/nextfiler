//! A copy that **converts and exports** an item that has no body bytes (#1874).
//!
//! A Google Drive native format returns 403 for `?alt=media` (#1868), and can be carried out only
//! after being converted to another format with `export`. Converting changes **the destination
//! name, the denominator and the handling of the source** all at once, so this file pins that
//! `cross_fs_copy_items` does not mix up those three.
//!
//! # Why the source mock is made to refuse `open_read`
//!
//! An implementation that falls through to `open_read` (= a mutation that dropped the conversion
//! judgment) **fails only there**. If the mock were simply readable, the copy would succeed
//! without conversion under a name that has no extension, and the test would go green in the
//! "only the name differs" form. If it is made **unreadable**, as the real Drive is, the mutation
//! that dropped the judgment fails with an error.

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

/// The `size` the listing returns. **It is not the amount of body bytes** (the value of a document
/// measured on 2026-08-26). It differs in order of magnitude from the actual number of bytes
/// exported (the length of [`EXPORTED`]).
const LISTING_SIZE: u64 = 25_403;

/// The body that `export` returns.
const EXPORTED: &[u8] = b"PK\x03\x04 exported docx bytes";

/// The setup of one native-format item: `(kind, exported body, whether it claims
/// `Content-Length`)`.
type NativeItem = (GoogleNativeKind, Vec<u8>, bool);

/// A **source** FS equivalent to Google Drive. A native format cannot be read with `open_read` and
/// can be carried only with `export`.
struct DriveMockFs {
    inner: Arc<MockFileSystem>,
    natives: Mutex<HashMap<PathBuf, NativeItem>>,
    /// The `(path, requested format)` that `open_export` received.
    exports: Mutex<Vec<(PathBuf, String)>>,
    /// The selection of export formats (#1885). In the implementation it corresponds to the value
    /// read from `ExportFormatCell`.
    formats: GoogleExportFormats,
    /// When set, `open_export` behaves like a Vids download whose operation never finishes: it
    /// returns only once the `cancelled` it was handed answers `true` (#3079).
    waits_until_cancelled: bool,
}

impl DriveMockFs {
    fn new(inner: Arc<MockFileSystem>) -> Self {
        Self {
            inner,
            natives: Mutex::new(HashMap::new()),
            exports: Mutex::new(Vec::new()),
            formats: GoogleExportFormats::default(),
            waits_until_cancelled: false,
        }
    }

    /// Makes `open_export` wait for the caller's cancellation (#3079).
    fn waiting_until_cancelled(mut self) -> Self {
        self.waits_until_cancelled = true;
        self
    }

    /// Replaces the selection of export formats (#1885).
    fn with_formats(mut self, formats: GoogleExportFormats) -> Self {
        self.formats = formats;
        self
    }

    /// Makes `path` a native format. `open_read` refuses and `export` returns `body`.
    fn with_native(self, path: &str, kind: GoogleNativeKind, body: &[u8]) -> Self {
        self.add_native(path, kind, body, true);
        self
    }

    /// The version that does not claim `Content-Length` (chunked transfer).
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
        // As with the real Drive, the body bytes cannot be read (#1868).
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

    /// What the listing carries is **the subdivided kind and an unreliable `size`** (#1874). The
    /// real Drive behaves that way.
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

    /// Writes (the source deletion of a Move) are delegated to the inner mock. It is needed so
    /// that a test that runs a single `MoveJob` goes through the real route all the way to the
    /// source deletion.
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.inner.as_writable()
    }

    /// An FS that delegates its capabilities to the base also identifies itself as the base in the
    /// identity judgment (the guard test of #1763).
    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        Some(self.inner.as_ref())
    }
}

impl ExportableFileSystem for DriveMockFs {
    /// The name is built through the same single source as the implementation
    /// (`GoogleNativeKind::plan`). If a separate spelling were assembled here, a mutation that
    /// breaks the extension rule would change in the test as well and slip through.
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
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError> {
        if self.waits_until_cancelled {
            // Bounded so that a job that never passes its cancellation fails instead of hanging.
            crate::tests::wait::until(cancelled, "the job's cancellation reaching open_export");
            return Err(AppError::OperationCancelled);
        }
        self.exports
            .lock()
            .unwrap()
            .push((path.to_path_buf(), plan.mime_type.to_string()));
        let (_, body, known_length) = self
            .native(path)
            .expect("an item for which a plan was made must always be exportable (the declaration and the implementation are a pair)");
        let len = known_length.then_some(body.len() as u64);
        Ok((Box::new(std::io::Cursor::new(body)), len))
    }
}

fn no_op_progress(_: ProgressInfo) {}

/// Collects only the progress denominators.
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

/// Copies once from the source (Drive equivalent) to the destination (path-based).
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

/// An FS whose source is a Google document named `メモ`.
fn drive_with_a_document() -> DriveMockFs {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC"]));
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "メモ");
    DriveMockFs::new(inner).with_native("gdrive://DOC", GoogleNativeKind::Document, EXPORTED)
}

/// **The exported body is placed at the destination under a name with an extension** (#1874).
///
/// If the conversion judgment is dropped, it fails with the 403 of `open_read`. If only the name
/// is dropped, the equality here finds `C:\dest\メモ` and fails.
#[test]
fn a_native_item_lands_under_a_name_with_the_extension() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy(drive_with_a_document(), dest, OverwriteChoice::Overwrite);

    assert!(run.result.is_ok(), "should be exportable: {:?}", run.result);
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.docx")),
        Some(EXPORTED.to_vec()),
        "the exported body must be placed under a name with an extension"
    );
    assert_eq!(
        run.src.exported(),
        vec![(
            PathBuf::from("gdrive://DOC"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document".to_string()
        )],
        "the requested format must pair with the destination's extension"
    );
}

/// **The actual byte count at the destination is taken from the `export` response. The listing's
/// `size` is not used as the denominator** (#1874).
///
/// Using the listing's value (25,403) would make the bar peg out on the first chunk for a 14-byte
/// export. The size hint is the same value, and when the destination is a cloud it becomes the
/// total in `Content-Range` — a false total makes the upload itself fail.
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
        "the listing's size must not be the denominator; got: {seen:?}"
    );
    assert!(
        seen.contains(&(EXPORTED.len() as u64)),
        "the actual exported byte count must be the denominator; got: {seen:?}"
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
        "the size hint must also be the actual exported byte count"
    );
}

/// **For a response that does not claim a length, "unknown" is passed. It is not filled in with a
/// guessed value** (#1874).
///
/// This checks at once that a chunked transfer without `Content-Length` can still be carried, and
/// that the implementation does not fill the listing's `size` back in there.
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
        "it must be carried even with an unknown length: {:?}",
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
    assert_eq!(
        hints,
        vec![None],
        "a length that was not claimed must not be filled in"
    );
}

/// **A conflict is checked by the name after export** (#1874).
///
/// If the destination already has `メモ.docx` but the lookup uses the original name (`メモ`), the
/// conflict is not picked up and the file is **overwritten without a confirmation**. Here the
/// "skip" choice is made, and it is checked by the existing content remaining — looking only at
/// the `Skipped` result cannot distinguish an implementation that merely failed to write at all.
#[test]
fn the_conflict_is_detected_against_the_exported_name() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\メモ.docx"]));
    let run = run_copy(drive_with_a_document(), dest, OverwriteChoice::Skip);

    assert!(run.result.is_ok());
    assert!(
        matches!(run.outcomes[0].kind, ItemOutcomeKind::Skipped),
        "it must conflict with the existing `メモ.docx` and be skipped; got: {:?}",
        run.outcomes[0].kind
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.docx")),
        None,
        "nothing must be written even though it was skipped"
    );
}

/// **Even with a flat-id destination, the name looked up is the one after export** (#1874 /
/// #774).
///
/// The test above has a path-based destination, where the conflict is picked up by `exists` on
/// the synthesized path. **Flat-id kinds (Box / Google Drive) do not go through that** — the
/// synthesized path does not become a valid id, so the name is matched with
/// `resolve_existing(dir, name)`. The windows being guarded are separate, so unless they are
/// checked as a pair, "overwrites without a confirmation only when the destination is a cloud"
/// remains (the form learned in #1871).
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
        "it must find the existing `メモ.docx` by name matching and skip; got: {:?}",
        outcomes[0].kind
    );
    assert!(
        dest.get_calls()
            .iter()
            .all(|c| !matches!(c, CallLog::CreateFile(..))),
        "no container must be created even though it was skipped; got: {:?}",
        dest.get_calls()
    );
}

/// **The numbering for "keep both" also applies to the name after export** (#1874 / #801).
///
/// Numbering with the original name gives `メモ~1` (no extension), and the exported docx is left
/// under a name that cannot be opened. `resolve_duplicate_name` numbers before the extension, so
/// when the pair is correct the result is `メモ~1.docx`.
#[test]
fn keep_both_numbers_the_exported_name_before_its_extension() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\メモ.docx"]));
    let run = run_copy(drive_with_a_document(), dest, OverwriteChoice::KeepBoth);

    assert!(
        run.result.is_ok(),
        "it should be written with numbering: {:?}",
        run.result
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ~1.docx")),
        Some(EXPORTED.to_vec()),
        "the number must go before the extension"
    );
}

/// **A converted item is `Converted` = a Move does not delete the source** (#1874).
///
/// The exported `.docx` is not identical to the native Drive document (comments, revision history
/// and the state of co-editing are lost). If `Copied` were returned, `MoveJob` would delete the
/// source, and those could not be restored.
///
/// **It is not folded into `CopiedPartial`** (PR#1884 review P2). While that suppresses the
/// source deletion of a Move, it also **drops the destination from the Undo record**, so even a
/// Copy that could safely be undone could no longer be undone. Only the former is meant to be
/// suppressed, so the kinds of result are separated.
#[test]
fn a_converted_item_is_reported_as_converted_so_move_keeps_the_source() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy(drive_with_a_document(), dest, OverwriteChoice::Overwrite);

    match &run.outcomes[0].kind {
        ItemOutcomeKind::Converted { dest } => assert_eq!(
            dest,
            &PathBuf::from("C:\\dest\\メモ.docx"),
            "the destination is the exported file (Undo can delete it)"
        ),
        other => panic!("a converted item must be Converted; got: {other:?}"),
    }
}

/// **The destination of a converted item remains in the Undo record** (PR#1884 review P2).
///
/// While `Converted` above was folded into `CopiedPartial`, `TransferUndoAccumulator::add_streaming`
/// discarded the `dest` of `CopiedPartial` and set `clean = false`. As a result, **a `.docx` that
/// had been created correctly dropped out of the Copy's Undo**, and "undoing the copy = deleting
/// the conversion result", which the Issue listed as something to consider, could not be done.
/// What is meant to be suppressed is only the source deletion of a Move, not the undoing of a
/// Copy.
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
        "the destination must be recorded so that Undo can delete the `.docx` that was created"
    );
    assert!(
        clean,
        "a converted copy has nothing left uncarried = reversible. Dropping clean here would take it out of Undo's scope"
    );
}

/// **A Move does not delete the source of a converted item** (#1874 / PR#1884 review P1).
///
/// Separating the kinds of result is not enough — if `MoveJob` counted `Converted` on the "may be
/// deleted" side, data would be lost. A deletion on Drive does not go through the Recycle Bin, so
/// it cannot be restored.
///
/// The same test also checks that **an item carried as is is deleted as before**. With only one
/// side, an implementation that "deletes nothing" (= a move that is no longer a move) would go
/// green.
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
                merged: false,
                paired: true,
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
        "the source of a converted item is not deleted / the source of an item carried as is is deleted"
    );
}

/// Among the items whose source remains after a Move, the only one known before attempting the
/// deletion is `Converted` (#2543).
///
/// The same 4 items as [`move_deletes_only_the_sources_it_carried_as_is`], and the answers pair
/// up. Fails when: `Copied` or `CopiedPartial` is counted as remaining (the tags under a deleted
/// item become a copy / an item that was not copied is treated as remaining) / `Converted` is not
/// counted (the tag on the top item is stripped although the source remains).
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
                merged: false,
                paired: true,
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
        "only the source of a converted item remains / carried as is, left uncarried and skipped are not counted"
    );
}

/// **`MoveJob` records only the source of a converted item as "remaining", and deletes the items
/// carried as is** (#2543).
///
/// This pins that the mapping of `sources_kept_by_conversion` is actually called inside the job.
/// With only the pure-function test (above), it stays green even if the call disappears — in that
/// case a move that includes a Google document is pushed on the success route as a reversible
/// Move (Undo puts the `.docx` back next to the source that still exists), and the tag on the
/// converted top item is stripped.
///
/// Fails when: `Converted` is not marked as remaining / even the `BIN` carried as is is put into
/// the remaining ones / `BIN` is not deleted.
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
        probe_sources: Vec::new(),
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
        .expect("transfer_undo is set");

    assert!(res.is_ok(), "the conversion is not a failure: {res:?}");
    assert_eq!(
        undo.retained_sources
            .iter()
            .map(|(_, p)| p.clone())
            .collect::<Vec<_>>(),
        vec![doc],
        "only the source of the converted item remains (the BIN carried as is is not included)"
    );
    assert!(
        undo.retained_sources.iter().all(|(fs, _)| {
            crate::domain::file_system::is_same_filesystem(fs.0.as_ref(), src_fs.as_ref())
        }),
        "the key carries the source FS"
    );
    assert!(
        undo.move_source_retained,
        "if even one source remains, the mark that suppresses a reversible Move is set"
    );
    assert!(
        inner.get_calls().contains(&CallLog::DeleteItems(vec![bin])),
        "only the BIN carried as is disappears from the source: {:?}",
        inner.get_calls()
    );
}

/// **When items left uncarried and conversion are mixed, it is `CopiedPartial`** (PR#1884 review
/// P2).
///
/// If it were tipped to `Converted` for the conversion alone, even a tree where a conflict skip
/// remains would be recorded as "everything was carried". The stricter constraint wins.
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
    // `写真.jpg` is already at the destination = the skip choice is made to create an item left
    // uncarried.
    let dest = Arc::new(MockFileSystem::new(vec![
        "C:\\dest",
        "C:\\dest\\フォルダー",
        "C:\\dest\\フォルダー\\写真.jpg",
    ]));
    dest.mark_as_dir(PathBuf::from("C:\\dest\\フォルダー"));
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
        "if something is left uncarried, it must be CopiedPartial, taking priority over conversion; got: {:?}",
        outcomes[0].kind
    );
}

/// **An item that could be carried as is remains `Copied` as before** (#1874).
///
/// This fails the mutation that satisfies the rule above with "always `CopiedPartial`". If this
/// stayed green, a Move would stop deleting the source even for an ordinary non-Drive copy — a
/// move that is no longer a move.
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

    assert!(
        result.is_ok(),
        "an ordinary file should be carried: {result:?}"
    );
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Copied { .. }),
        "an item that was not converted must remain Copied; got: {:?}",
        outcomes[0].kind
    );
    assert!(
        src.exported().is_empty(),
        "export must not be fired at an ordinary file"
    );
    assert_eq!(
        dest.get_write_data(Path::new("C:\\dest\\写真.jpg")),
        Some(b"jpeg bytes".to_vec()),
        "both the name and the content are unchanged"
    );
}

// ─── Selecting the format (#1885) ────────────────────────────────────────

/// An FS whose source is a Google document named `メモ`, with **the format selection replaced**.
fn drive_with_a_document_using(formats: GoogleExportFormats) -> DriveMockFs {
    drive_with_a_document().with_formats(formats)
}

/// A selection that sends only documents to PDF and leaves the others at the default.
fn documents_as_pdf() -> GoogleExportFormats {
    GoogleExportFormats {
        document: DocumentFormat::Pdf,
        ..GoogleExportFormats::default()
    }
}

/// **The configured format takes effect on both the destination name and the `mimeType` that is
/// fired, at the same time** (#1885).
///
/// An implementation that affects only one of them leaves a file at the destination whose content
/// is PDF but which calls itself `.docx` (or the reverse), and reports the copy as a success —
/// from the user's point of view it is nothing but a "file that cannot be opened". This checks
/// that the pair #1874 guarded with a fixed value is kept even when a selection comes in.
#[test]
fn the_configured_format_changes_both_the_destination_name_and_the_requested_mime() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let run = run_copy(
        drive_with_a_document_using(documents_as_pdf()),
        dest,
        OverwriteChoice::Overwrite,
    );

    assert!(run.result.is_ok(), "should be exportable: {:?}", run.result);
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.pdf")),
        Some(EXPORTED.to_vec()),
        "it must be placed with the extension of the chosen format"
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.docx")),
        None,
        "it must not be placed with the default extension"
    );
    assert_eq!(
        run.src.exported(),
        vec![(PathBuf::from("gdrive://DOC"), "application/pdf".to_string())],
        "the format that is fired must also follow the selection"
    );
}

/// **A separate selection takes effect per kind** (#1885).
///
/// If the four kinds shared a single setting, making spreadsheets CSV would also drag documents
/// along (or the kinds would be mixed up and a docx with `.csv` would come out). The selection is
/// independent per kind, and this pins that it **is looked up only from that kind's enum**.
#[test]
fn each_kind_reads_its_own_selection() {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC"]));
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "集計");
    let src = DriveMockFs::new(inner)
        .with_native("gdrive://DOC", GoogleNativeKind::Spreadsheet, EXPORTED)
        // Documents are PDF and spreadsheets are CSV. Only the latter should be looked up.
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
        "a spreadsheet must follow the spreadsheet selection"
    );
    assert_eq!(
        run.src.exported(),
        vec![(PathBuf::from("gdrive://DOC"), "text/csv".to_string())],
        "the document selection (PDF) must not be carried over"
    );
}

/// **A conflict is checked by "the name exported in the chosen format" (path-based destination)**
/// (#1885 / #1874).
///
/// If the lookup uses the default `メモ.docx` without reflecting the selection, then even when
/// the destination already has `メモ.pdf` the conflict is not picked up and the file is
/// **overwritten without a confirmation**. The invariant that #1874 guarded for the default name
/// must still hold in the same place now that the name moves with the setting.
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
        "it must conflict with the existing `メモ.pdf` and be skipped; got: {:?}",
        run.outcomes[0].kind
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ.pdf")),
        None,
        "nothing must be written even though it was skipped"
    );
}

/// **Even with a flat-id destination, the name looked up is "the name exported in the chosen
/// format"** (#1885 / #1874).
///
/// The test above has a path-based destination, where the conflict is picked up by `exists` on
/// the synthesized path. Flat-id kinds (Box / Google Drive) do not go through that and match the
/// name with `resolve_existing(dir, name)` — **the windows being guarded are separate**, so
/// unless they are checked as a pair, "overwrites without a confirmation, in the configured
/// format, only when the destination is a cloud" remains. In #1874 a check on only one of them
/// actually let a mutation slip through.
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
        "it must find the existing `メモ.pdf` by name matching and skip; got: {:?}",
        outcomes[0].kind
    );
    assert!(
        dest.get_calls()
            .iter()
            .all(|c| !matches!(c, CallLog::CreateFile(..))),
        "no container must be created even though it was skipped; got: {:?}",
        dest.get_calls()
    );
}

/// **The numbering for "keep both" also goes before the extension of the chosen format** (#1885 /
/// #801).
///
/// If only the numbering looked at the default extension, `メモ~1.docx` would come out, leaving a
/// file whose content is PDF but which carries a Word name. It cannot happen if the name after
/// export is produced from a single place.
#[test]
fn keep_both_numbers_the_configured_name_before_its_extension() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\メモ.pdf"]));
    let run = run_copy(
        drive_with_a_document_using(documents_as_pdf()),
        dest,
        OverwriteChoice::KeepBoth,
    );

    assert!(
        run.result.is_ok(),
        "it should be written with numbering: {:?}",
        run.result
    );
    assert_eq!(
        run.dest.get_write_data(Path::new("C:\\dest\\メモ~1.pdf")),
        Some(EXPORTED.to_vec()),
        "the number must go before the extension of the chosen format"
    );
}

/// **An item that was converted and exported is not queued for the post-copy verification**
/// (#1387).
///
/// The exported `.docx` cannot be compared with the source's byte sequence. If it were queued,
/// the verification would always report a "mismatch". It fails with a mutation that also queues
/// the converted item. An item carried as is is queued (to tell this apart from a mutation that
/// empties the queue).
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
    assert_eq!(
        pairs.len(),
        1,
        "only the BIN that was carried is queued: {pairs:?}"
    );
    assert_eq!(pairs[0].src, PathBuf::from("gdrive://BIN"));
    assert_eq!(pairs[0].dest, PathBuf::from("C:\\dest\\写真.jpg"));
}

/// **A cancellation reaches the wait for a prepared export** (#3079). A Google Vids copy waits
/// for Drive's download operation before a byte can be read; if the job did not hand its
/// cancellation down, cancelling would do nothing until the operation's deadline (minutes).
///
/// The mock waits until the `cancelled` it is handed answers `true`, and panics after
/// `ASYNC_RESULT_TIMEOUT` otherwise — a job that passes `|| false` fails here.
#[test]
fn cancelling_during_an_export_wait_stops_the_copy() {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC"]));
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "記録");
    let src = Arc::new(
        DriveMockFs::new(inner)
            .with_native("gdrive://DOC", GoogleNativeKind::Vids, EXPORTED)
            .waiting_until_cancelled(),
    );
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    // Raised from the progress callback, i.e. once the job has started working on the item.
    let progress = |_: ProgressInfo| cancel.store(true, std::sync::atomic::Ordering::Relaxed);

    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://DOC")],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &progress,
        Some(&cancel),
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "the copy must end as cancelled: {result:?}"
    );
    assert_eq!(
        dest.get_write_data(Path::new("C:\\dest\\記録.mp4")),
        None,
        "nothing may be written for an item cancelled before its content was ready"
    );
}

/// **A cancellation that came while the export was prepared stops the item before the
/// destination is opened, even when the export still answered** (PR#3189 review P2).
///
/// The source mock ignores `cancelled` and returns its reader, as Drive does when the last poll
/// or the `downloadUri` answers after the user cancelled. The existing `記録.mp4` is chosen to be
/// overwritten; an overwrite opens it with truncation, so a job that went on to `open_write`
/// would empty it before the transfer loop noticed the cancellation.
#[test]
fn a_cancellation_during_the_export_keeps_the_existing_destination() {
    let inner = Arc::new(MockFileSystem::new(vec!["gdrive://DOC"]));
    inner.set_item_name(PathBuf::from("gdrive://DOC"), "記録");
    let src = Arc::new(DriveMockFs::new(inner).with_native(
        "gdrive://DOC",
        GoogleNativeKind::Vids,
        EXPORTED,
    ));
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\記録.mp4"]));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    // Raised once the job reports the item, i.e. while its export is being opened.
    let progress = |_: ProgressInfo| cancel.store(true, std::sync::atomic::Ordering::Relaxed);

    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://DOC")],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &progress,
        Some(&cancel),
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "the copy must end as cancelled: {result:?}"
    );
    let touched: Vec<_> = dest
        .get_calls()
        .into_iter()
        .filter(|c| {
            matches!(
                c,
                CallLog::OpenWrite(..) | CallLog::CreateFile(..) | CallLog::Rename(..)
            )
        })
        .collect();
    assert!(
        touched.is_empty(),
        "the destination must not be opened, created or set aside after a cancellation: {touched:?}"
    );
}
