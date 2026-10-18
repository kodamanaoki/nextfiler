use crate::application::job_manager::{FileOperationNotifier, JobId};
use crate::domain::ProgressInfo;
use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
use crate::domain::error::AppError;
use crate::domain::job_ui::UnattendedPolicy;
use crate::presentation::dialogs::duplicate_dialog::DeleteTarget;
use crate::presentation::dialogs::file_operation_dialog::CompressChoice;
use crate::presentation::dialogs::service::{DialogService, ProgressDialog};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

pub type CompletionLog = (usize, Result<(), String>);

pub struct CapturingFileOperationNotifier {
    pub progress: Arc<Mutex<Vec<ProgressInfo>>>,
    pub completions: Arc<Mutex<Vec<CompletionLog>>>,
    /// 完了通知に載った `TransferUndoInfo`（実績）。ジョブが「実際に適用/転送できた分」を
    /// 成否に関わらず正しく報告しているかを検証するために保持する（#939）。
    pub transfer_undos: Arc<Mutex<Vec<Option<crate::application::job_manager::TransferUndoInfo>>>>,
    /// 完了通知に載った `TransferReport`（運ばれなかった項目の一覧。#1904）。
    /// **`transfer_undos` と別に持つ**——上書きした転送では Undo の記録が落ちるので、
    /// あちらだけを見ていると「一覧も出ていない」と区別が付かない。
    pub transfer_reports: Arc<Mutex<Vec<Option<crate::application::job_manager::TransferReport>>>>,
    /// 完了通知に載った操作の対象（`FileJob::log_subjects`。永続操作ログ #1449）。
    pub subjects: Arc<Mutex<Vec<Option<crate::application::operation_log::OperationSubjects>>>>,
    /// ジョブ本体の panic から変えられた完了（#2626）の文言。`run_job` が panic を `Err` の
    /// 完了へ変えるので、ジョブ内の `assert!` や mock の「呼ばれてはいけない」`panic!` が
    /// `is_err()` だけを見るテストで**期待どおりの失敗として緑になる**。それを防ぐため、
    /// [`accept_job_panics`](Self::accept_job_panics) を立てていない限り `wait_*` が即座に落とす。
    job_panics: Arc<Mutex<Vec<String>>>,
    accept_job_panics: bool,
}

impl Default for CapturingFileOperationNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl CapturingFileOperationNotifier {
    pub fn new() -> Self {
        Self {
            progress: Arc::new(Mutex::new(Vec::new())),
            completions: Arc::new(Mutex::new(Vec::new())),
            transfer_undos: Arc::new(Mutex::new(Vec::new())),
            transfer_reports: Arc::new(Mutex::new(Vec::new())),
            subjects: Arc::new(Mutex::new(Vec::new())),
            job_panics: Arc::new(Mutex::new(Vec::new())),
            accept_job_panics: false,
        }
    }

    /// ジョブの panic を期待するテスト用（#2626）。panic 由来の完了を待ちで落とさない。
    pub fn accept_job_panics() -> Self {
        Self {
            accept_job_panics: true,
            ..Self::new()
        }
    }

    /// `JobManager` に投入した `op_type` のジョブが完了するまで待つ。
    ///
    /// `JobManager::run_job` はジョブ本体（＝`MockFileSystem` への呼び出し）を実行した**後**に
    /// `notify_complete` するため、完了通知が届いた時点で `MockFileSystem::get_calls()` への
    /// 記録は済んでいる。また registry からの削除も `notify_complete` より前なので、
    /// 通知を観測した時点で `JobManager::job_status()` は確実に `None` を返す（#450）。
    ///
    /// 固定 sleep で待つと、他のビルドで混んだマシンでは待ち足りずにフレーキーになるため、
    /// 条件が満たされるまでポーリングする（#1076 / #1143）。
    ///
    /// 完了通知はレーンを問わず全ジョブが同じ `FileOperationNotifier` に流すので、
    /// 通知の件数ではなく `op_type` で目的のジョブを特定する（別種のジョブの完了で
    /// 待ちを抜けると、固定 sleep と同じフレーキーに戻る）。
    ///
    /// 待ちの目印は `completions` への push。`notify_complete` は**それ以外の記録
    /// （`transfer_undos`）を先に済ませてから** `completions` へ push する契約なので、
    /// この待ちを抜けた時点でどの記録も読める。
    pub fn wait_for_completion(&self, op_type: usize) {
        self.wait_until(
            || {
                self.completions
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(completed_op, _)| *completed_op == op_type)
            },
            &format!("op_type={op_type} のジョブ完了通知"),
        );
    }

    /// 完了通知が `count` 件たまるまで待つ。
    ///
    /// 同一テストが複数ジョブを投入し、`completions` の**並び**まで検証する場合に使う
    /// （`op_type` 単位で待つと、まだ届いていない後続ジョブを取りこぼす）。
    pub fn wait_for_completion_count(&self, count: usize) {
        self.wait_until(
            || self.completions.lock().unwrap().len() >= count,
            &format!("{count} 件のジョブ完了通知"),
        );
    }

    /// `cond` が真になるまでポーリングする。タイムアウト時は何を待っていたかを示して panic する。
    ///
    /// 上限は [`crate::tests::wait`] の共通値。**ここで短く取ってはいけない**——この待ちは
    /// 同期の手段であって、完了通知の速さの検査ではない（#1689）。
    ///
    /// 待っている間にジョブの panic が完了として届いたら、待ちを抜けずにその場で落とす（#2626）。
    ///
    /// **`cond()` を先に評価してから panic の記録を見る。** `notify_complete` は `job_panics` を
    /// `completions` より先に書くので、この順なら `cond()` が観測した完了の panic は必ず見える。
    /// 逆順だと、記録を見た直後に両方が書かれて `cond()` だけが真になり、すり抜ける。
    fn wait_until(&self, cond: impl Fn() -> bool, waiting_for: &str) {
        crate::tests::wait::until(
            || {
                let done = cond();
                if !self.accept_job_panics {
                    let panics = self.job_panics.lock().unwrap();
                    assert!(
                        panics.is_empty(),
                        "ジョブが panic した（run_job が Err の完了に変えた）: {panics:?}"
                    );
                }
                done
            },
            waiting_for,
        );
    }
}

impl FileOperationNotifier for CapturingFileOperationNotifier {
    fn notify_progress(&self, _job_id: JobId, info: ProgressInfo) {
        self.progress.lock().unwrap().push(info);
    }

    fn notify_complete(
        &self,
        _job_id: JobId,
        op_type: usize,
        result: Result<(), AppError>,
        transfer_undo: Option<crate::application::job_manager::TransferUndoInfo>,
        transfer_report: Option<crate::application::job_manager::TransferReport>,
        subjects: Option<crate::application::operation_log::OperationSubjects>,
    ) {
        if let Err(AppError::InternalError(crate::domain::error::ErrorDetail::Localized {
            key,
            args,
        })) = &result
            && *key == crate::application::job_manager::JOB_PANICKED_KEY
        {
            self.job_panics.lock().unwrap().push(format!("{args:?}"));
        }
        let res: Result<(), String> = result.map_err(|e| e.to_string());
        // `completions` への push は**最後**に行う。`wait_for_completion` はこれを完了の
        // 目印にしているので、先に他の記録を済ませておかないと、待ちを抜けた側が
        // `transfer_undos` をまだ空の状態で読んでしまう（記録先が別の Mutex なので、
        // 目印より後に push すると順序が保証されない）。
        self.transfer_undos.lock().unwrap().push(transfer_undo);
        self.transfer_reports.lock().unwrap().push(transfer_report);
        self.subjects.lock().unwrap().push(subjects);
        self.completions.lock().unwrap().push((op_type, res));
    }
}

/// 進捗ダイアログのモックが記録する出来事（#2021）。どのジョブの窓に何が届いたかを、
/// ジョブごとに独立した窓であることを含めてテストから確かめる。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgressEvent {
    Created {
        job_id: JobId,
        slot: usize,
    },
    Progress {
        job_id: JobId,
        processed_items: usize,
    },
    Label {
        job_id: JobId,
        text: String,
    },
    Closed {
        job_id: JobId,
    },
}

/// 進捗ダイアログのモック。`set_rate` に渡された文字列に加え、どのジョブの窓へ何が
/// 届いたかを [`ProgressEvent`] として記録し、速度・残り時間の配線（#904）と
/// ジョブごとの窓の独立性（#2021）の両方をテストから確かめられるようにする。
pub struct MockProgressDialog {
    pub job_id: JobId,
    pub events: Arc<Mutex<Vec<ProgressEvent>>>,
    pub rate_texts: Arc<Mutex<Vec<String>>>,
}
impl ProgressDialog for MockProgressDialog {
    fn show(
        &mut self,
        _title: &str,
        _operation: &str,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    fn set_progress(&self, info: &crate::domain::file_system::ProgressInfo) {
        self.events.lock().unwrap().push(ProgressEvent::Progress {
            job_id: self.job_id,
            processed_items: info.processed_items,
        });
    }
    fn set_operation_label(&self, text: &str) {
        self.events.lock().unwrap().push(ProgressEvent::Label {
            job_id: self.job_id,
            text: text.to_string(),
        });
    }
    fn set_rate(&self, text: &str) {
        self.rate_texts.lock().unwrap().push(text.to_string());
    }
    fn reveal(&self) {}
    fn close(&mut self) {
        self.events.lock().unwrap().push(ProgressEvent::Closed {
            job_id: self.job_id,
        });
    }
}

type RegisteredFolderDialogResult = (
    Option<crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick>,
    bool,
);
/// 圧縮ダイアログ（#866 / #1650 / #1454 / #1478）の戻り値 ＝ (入力されたアーカイブ名,
/// コンボで選ばれた形式, パスワード欄の文字列, 圧縮レベル, 個別圧縮のチェック状態)。
type CompressDialogResult = (String, ArchiveFormat, String, CompressionLevel, bool);
/// 圧縮ダイアログへ渡された引数 ＝ (初期名, 初期選択形式, 初期選択レベル)。
type CompressDialogCall = (String, ArchiveFormat, CompressionLevel);
/// 分割ダイアログ（#868）の戻り値 ＝ (入力された基底名, サイズ欄の文字列)。
type SplitDialogResult = (String, String);
/// 分割ダイアログへ渡された引数 ＝ (初期名, 初期サイズ, プリセット候補)。
type SplitDialogCall = (String, String, Vec<String>);
/// 新規フォルダー作成ダイアログ（#1412 / #1483）の戻り値
/// ＝ (入力されたフォルダー名, 移動するか, 作成後に開くか)。
type CreateDirDialogResult = (String, bool, bool);
/// 展開先ダイアログ（#1364）の戻り値 ＝ (入力された展開先, 単一ルートを剥がすか)。
type ExtractDialogResult = (String, bool);
/// 宛先入力ダイアログ（#2017 / #1473）の戻り値
/// ＝ (入力された宛先, 選ばれた衝突方針, 名前欄の文字列〔行が無ければ `None`〕)。
type TransferDestDialogResult = (String, Option<UnattendedPolicy>, Option<String>);
/// 宛先入力ダイアログへ渡された引数 ＝ (タイトル, 初期値, 初期方針, 名前行の初期値)。
/// 4 つめは `copy-as` / `move-as`（#1473）から開いたときだけ `Some`。
type TransferDestDialogCall = (String, String, Option<UnattendedPolicy>, Option<String>);
/// リンク作成の宛先入力ダイアログ（#1342）の戻り値 ＝ (入力された宛先, 選ばれた種類)。
type CreateLinkDialogResult = (String, crate::domain::link::LinkMode);

/// フォルダー比較ダイアログが開いている間に走らせる処理（#2283）。
type CompareDuringModal = Arc<
    Mutex<
        Option<
            Box<dyn FnOnce(&mut crate::presentation::windows::window_state::WindowState) + Send>,
        >,
    >,
>;

pub struct MockDialogService {
    pub error_calls: Arc<Mutex<Vec<(String, String)>>>,
    pub confirm_results: Arc<Mutex<VecDeque<bool>>>,
    /// 汎用の確認ダイアログへ渡された `(タイトル, 本文)` の記録（#1484）。
    /// 「出したかどうか」を戻り値の積み残しではなく呼び出し列で観測する
    /// （[`rename_calls`](Self::rename_calls) と同じ理由——既定 `false` を返すモックでは
    /// 「呼ばれて拒否された」と「呼ばれなかった」が結果から区別できない）。
    pub confirm_calls: Arc<Mutex<Vec<(String, String)>>>,
    pub rename_results: Arc<Mutex<VecDeque<Option<String>>>>,
    /// 単一リネームダイアログに渡された現在名の記録（#1274 の `..` 除外の検証用）。
    /// 「開いたかどうか」を戻り値の積み残しではなく呼び出し列で観測する。
    pub rename_calls: Arc<Mutex<Vec<String>>>,
    pub delete_confirm_results: Arc<Mutex<VecDeque<bool>>>,
    /// 直近の削除確認ダイアログに渡された表示名一覧（実名が渡ることの検証用）。
    pub delete_confirm_names: Arc<Mutex<Vec<String>>>,
    /// 直近の削除確認ダイアログが恒久削除として呼ばれたか（#862）。
    pub delete_confirm_permanent: Arc<Mutex<Option<bool>>>,
    /// 直近の削除確認ダイアログに渡された見出し（条件付き削除, #2240）。`None` は既定の見出し。
    pub delete_confirm_summary: Arc<Mutex<Option<String>>>,
    pub overwrite_results: Arc<
        Mutex<VecDeque<crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice>>,
    >,
    /// 上書き確認ダイアログに渡された競合情報の記録（#801 の比較材料の検証用）。
    pub overwrite_conflicts: Arc<Mutex<Vec<crate::domain::job_ui::ConflictInfo>>>,
    /// 上書き確認ダイアログの**関門**（#1475）。`true` の間、`show_overwrite_confirm_dialog` は
    /// 入口で `overwrite_events` に `"enter"` を積んだまま戻らず、利用者がダイアログを閉じるまで
    /// モーダルループが回り続ける状態を模す。[`release_overwrite_dialogs`] で開ける。
    ///
    /// 「2 枚目が 1 枚目の閉じる前に開かない」は、**1 枚目を開いたまま**にしないと測れない
    /// ——即座に戻るモックでは、門があってもなくても呼び出し列は同じになる（#1689 の
    /// 「関門つきモックで未完了を作る」と同じ形）。
    ///
    /// [`release_overwrite_dialogs`]: Self::release_overwrite_dialogs
    pub overwrite_hold: Arc<(Mutex<bool>, std::sync::Condvar)>,
    /// 上書き確認ダイアログの入口（`"enter"`）と出口（`"exit"`）の列。門の有無は
    /// この並び（`enter, exit, enter, exit` か `enter, enter, …` か）で見る。
    pub overwrite_events: Arc<Mutex<Vec<&'static str>>>,
    pub registered_folder_results: Arc<Mutex<VecDeque<RegisteredFolderDialogResult>>>,
    /// 一括リネームダイアログ（#935）の戻り値。`None` を積むとキャンセル相当。
    pub batch_rename_results:
        Arc<Mutex<VecDeque<Option<crate::application::batch_rename::RenamePlan>>>>,
    /// 直近の一括リネームダイアログに渡された `(パス, 表示名)` 一覧（対象の検証用）。
    pub batch_rename_items: Arc<Mutex<Vec<(std::path::PathBuf, String)>>>,
    /// 直近の一括リネームダイアログに渡された名前付きプリセットの一覧（#1452。入力の検証用）。
    pub batch_rename_presets_in: Arc<Mutex<Vec<crate::domain::config::BatchRenamePresetConfig>>>,
    /// 一括リネームダイアログが返すプリセット一覧（#1452）。`Some` を入れると
    /// 「利用者が保存・削除した」相当になり、呼び出し側が設定へ書き戻すはずである。
    pub batch_rename_presets_out:
        Arc<Mutex<Option<Vec<crate::domain::config::BatchRenamePresetConfig>>>>,
    /// フォルダー比較ダイアログ（#861）の戻り値。`None` を積むとキャンセル相当。
    pub compare_results:
        Arc<Mutex<VecDeque<Option<crate::application::folder_compare::CompareCriteria>>>>,
    /// 直近のフォルダー比較ダイアログに渡された逆ペインのパス（比較相手の検証用）。
    pub compare_other_path: Arc<Mutex<Option<String>>>,
    /// フォルダー比較ダイアログが「開いている間」に 1 度だけ走らせる処理（#2283）。
    ///
    /// モーダル中に非同期のペイン遷移が完了する状況を再現する。`with_modal_pump` が載せた
    /// `WindowState` を受け取る（製品側はモーダル中に `WindowState` を借りていない, #1942）。
    pub compare_during_modal: CompareDuringModal,
    /// 重複検索オプションダイアログ（#1466）の戻り値。`None` を積むとキャンセル相当。
    /// 積まれていなければキャンセル（他ダイアログの既定と同じ）。
    pub duplicate_options_results: Arc<
        Mutex<
            VecDeque<
                Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions>,
            >,
        >,
    >,
    /// 重複検索オプションダイアログへ渡された要求（呼び出しごとに 1 要素）。
    pub duplicate_options_requests: Arc<
        Mutex<Vec<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest>>,
    >,
    /// 同期プレビュー（#940 / #1383）の戻り値。空なら `Cancel` 相当。
    pub sync_preview_results:
        Arc<Mutex<VecDeque<crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome>>>,
    /// 直近の同期プレビューに渡された走査結果（差分の検証用）。
    pub sync_preview_scan: Arc<Mutex<Option<crate::application::folder_sync::SyncScan>>>,
    /// 直近の同期プレビューに渡された初期モード・オプション・上書き（#1383。再走査の引き継ぎの
    /// 検証用）。
    pub sync_preview_initial: Arc<
        Mutex<
            Option<(
                crate::application::folder_sync::SyncMode,
                crate::application::folder_sync::SyncOptions,
                crate::application::folder_sync::SyncOverrides,
            )>,
        >,
    >,
    /// 直近の同期プレビューに渡された `(左, 右)` の表示パス（向きの検証用）。
    pub sync_preview_paths: Arc<Mutex<Option<(String, String)>>>,
    /// ファイル検証ダイアログ（#643）へ渡された計算結果。呼び出しごとに 1 要素積む
    /// （空の結果でも開いたことが分かるよう、`Option` ではなく呼び出し列で持つ）。
    pub file_verify_calls: Arc<Mutex<Vec<Vec<crate::application::file_hash::FileHashEntry>>>>,
    /// ファイル検証ダイアログへ渡された「署名検証を行う対象だったか」（#1240）。
    /// `file_verify_calls` と同じ添字で並ぶ。
    pub file_verify_signature_checked: Arc<Mutex<Vec<bool>>>,
    /// 重複ファイルダイアログ（#879）の戻り値。`None` を積むと「閉じただけ」相当。
    pub duplicate_results: Arc<Mutex<VecDeque<Option<Vec<DeleteTarget>>>>>,
    /// 直近の重複ファイルダイアログへ渡された走査結果（判定の検証用）。
    pub duplicate_scan: Arc<Mutex<Option<crate::application::duplicate_finder::DuplicateScan>>>,
    /// 入力ダイアログ（`show_input_dialog`）の戻り値。`None` を積むとキャンセル相当。
    /// 進捗ダイアログの速度・残り時間の行に渡された文字列（#904）。
    pub progress_rate_texts: Arc<Mutex<Vec<String>>>,
    /// 進捗ダイアログを作ったときに渡された件数（単一ファイル用か複数用かの選択に効く, #2577）。
    pub progress_created_totals: Arc<Mutex<Vec<usize>>>,
    /// 進捗ダイアログへ届いた出来事（生成・進捗・ラベル・close）の記録（#2021）。
    /// ジョブごとに独立した窓であることをテストから確かめるために使う。
    pub progress_events: Arc<Mutex<Vec<ProgressEvent>>>,
    pub input_results: Arc<Mutex<VecDeque<Option<String>>>>,
    /// 入力ダイアログに渡された `(タイトル, 初期値)` の記録（#1087 の複製名の検証用）。
    /// ダイアログを開いたかどうかの判定にも使う。
    pub input_calls: Arc<Mutex<Vec<(String, String)>>>,
    /// 複製の名前入力（`show_duplicate_name_dialog`, #2677）が返す複製数欄の文字列。名前は
    /// `input_results` から取り、こちらが空なら `"1"`（欄を触らずに確定した相当）。
    pub duplicate_count_results: Arc<Mutex<VecDeque<String>>>,
    /// 圧縮ダイアログ（#866）の戻り値。`None` を積むとキャンセル相当。
    pub compress_results: Arc<Mutex<VecDeque<Option<CompressDialogResult>>>>,
    /// 圧縮ダイアログに渡された `(初期名, 初期選択形式, 初期選択レベル)` の記録。
    /// **初期選択まで記録する**のは、前回選択の復元が効いていることをテストで確かめるため。
    pub compress_calls: Arc<Mutex<Vec<CompressDialogCall>>>,
    /// 一覧エクスポートのオプションダイアログ（#1366）の戻り値。`None` を積むとキャンセル相当。
    /// 積んでいなければ `None`（開いても何も書き出さない）。
    pub export_list_results:
        Arc<Mutex<VecDeque<Option<crate::application::list_export::ExportOptions>>>>,
    /// オプションダイアログへ渡された対象の素性の記録（開いたかどうかと、件数・再帰の可否）。
    pub export_list_calls:
        Arc<Mutex<Vec<crate::presentation::dialogs::export_list_dialog::ExportDialogRequest>>>,
    /// チェックサムファイルの作成ダイアログ（#1391）の戻り値。`None` を積むとキャンセル相当。
    /// 積んでいなければ `None`。
    pub checksum_create_results: Arc<
        Mutex<
            VecDeque<
                Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice>,
            >,
        >,
    >,
    /// 作成ダイアログへ渡された対象の素性の記録。
    pub checksum_create_calls: Arc<
        Mutex<Vec<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest>>,
    >,
    /// ファイル一括作成ダイアログ（#2678）の戻り値。`None` を積むとキャンセル相当。
    /// 積んでいなければ `None`。
    pub bulk_create_results: Arc<
        Mutex<VecDeque<Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice>>>,
    >,
    /// 一括作成ダイアログへ渡された材料の記録。
    pub bulk_create_calls:
        Arc<Mutex<Vec<crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest>>>,
    /// チェックサムで検証（#1391）の結果ダイアログへ渡された結果の記録。
    pub checksum_verify_calls:
        Arc<Mutex<Vec<crate::application::checksum_file::ChecksumVerifyOutcome>>>,
    /// 文字コード変換ダイアログ（#1369）の戻り値。`None` を積むとキャンセル相当。
    /// 積んでいなければ `None`。
    pub text_convert_results: Arc<
        Mutex<
            VecDeque<Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice>>,
        >,
    >,
    /// 文字コード変換ダイアログへ渡された判定結果の記録。
    pub text_convert_calls:
        Arc<Mutex<Vec<crate::presentation::dialogs::text_convert_dialog::TextConvertRequest>>>,
    /// 自動仕分けダイアログ（#1368）の戻り値。`None` を積むとキャンセル相当。
    /// 積んでいなければ `None`。
    pub similar_sort_results: Arc<
        Mutex<
            VecDeque<Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice>>,
        >,
    >,
    /// 自動仕分けダイアログへ渡された材料の記録。
    pub similar_sort_calls:
        Arc<Mutex<Vec<crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest>>>,
    /// 保存先の選択（#1366）の戻り値。`None` を積むとキャンセル相当。
    pub export_path_results: Arc<Mutex<VecDeque<Option<std::path::PathBuf>>>>,
    /// 保存先の選択に渡された形式の記録。
    pub export_path_calls: Arc<Mutex<Vec<crate::application::list_export::ExportFormat>>>,
    /// パスワード入力ダイアログ（#1397）の戻り値。`None` を積むとキャンセル相当。
    pub archive_password_results: Arc<Mutex<VecDeque<Option<String>>>>,
    /// パスワード入力ダイアログに渡された `(書庫名, 文言の種類)` の記録。**種類まで記録する**
    /// のは、間違えた後に文言が入力し直しへ変わることをテストで確かめるため。
    pub archive_password_calls: Arc<
        Mutex<
            Vec<(
                String,
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
            )>,
        >,
    >,
    /// パスワード入力ダイアログを**開いている最中**に走らせる仕掛け（#1961）。既定は `None`。
    ///
    /// 製品のモーダルループは開いている間も投函を配送するので、「1 枚目が開いている最中に
    /// 2 枚目が届く」形が起こる。答えを返す前にここを走らせると、その形をテストから作れる
    /// （`crate::tests::modal_pump::deliver_pending` を呼ぶ）。
    #[allow(clippy::type_complexity)]
    pub archive_password_on_show: Arc<Mutex<Option<Box<dyn Fn() + Send>>>>,
    /// 分割ダイアログ（#868）の戻り値 `(基底名, サイズ欄の文字列)`。`None` はキャンセル相当。
    pub split_results: Arc<Mutex<VecDeque<Option<SplitDialogResult>>>>,
    /// 分割ダイアログに渡された `(初期名, 初期サイズ, プリセット候補)` の記録。**候補まで
    /// 記録する**のは、プリセットが訳文込みで組み立てられて届くことをテストで確かめるため。
    pub split_calls: Arc<Mutex<Vec<SplitDialogCall>>>,
    /// 新規フォルダー作成ダイアログ（#1412 / #1483）の戻り値
    /// `(名前, 選択項目を移動するか, 作成後に開くか)`。`None` を積むとキャンセル相当。
    pub create_dir_results: Arc<Mutex<VecDeque<Option<CreateDirDialogResult>>>>,
    /// 新規フォルダー作成ダイアログに渡された
    /// `(移動を提示したか, 移動の初期チェック状態, 進入の初期チェック状態)` の記録。
    /// **提示の有無まで記録する**のは、選択が無いときに移動のチェックボックスを出さないことを
    /// テストで確かめるため。進入の初期値は前回の選択が設定から復元されることの検証用。
    pub create_dir_calls: Arc<Mutex<Vec<(bool, bool, bool)>>>,
    /// 展開先ダイアログ（#1364）の戻り値 `(展開先, 単一ルートを剥がすか)`。
    /// `None` を積むとキャンセル相当。
    pub extract_results: Arc<Mutex<VecDeque<Option<ExtractDialogResult>>>>,
    /// 展開先ダイアログに渡された `(初期値, 初期チェック状態)` の記録。**初期チェックまで
    /// 記録する**のは、前回の選択が設定から復元されることをテストで確かめるため。
    pub extract_calls: Arc<Mutex<Vec<(String, bool)>>>,
    /// 宛先入力ダイアログ（`show_transfer_dest_dialog`）の戻り値（#2017）。`None` を積むと
    /// キャンセル相当。
    pub transfer_dest_results: Arc<Mutex<VecDeque<Option<TransferDestDialogResult>>>>,
    /// 宛先入力ダイアログに渡された `(タイトル, 初期値, 初期方針, 名前行の初期値)` の記録。
    /// **初期方針まで記録する**のは、設定の値がコンボの初期値へ届いていることをテストで
    /// 確かめるため。名前行の初期値（#1473）は、素の `C` / `M` に名前欄が漏れていないことと、
    /// 出所名が初期値に座っていることを見るため。
    pub transfer_dest_calls: Arc<Mutex<Vec<TransferDestDialogCall>>>,
    /// 宛先入力ダイアログに渡された検証行の記録（#1387 / #2621）。`Some(Copy|Move)` なら向きごと
    /// の行が出る、`None` なら行が出ない。
    pub transfer_dest_verify_calls: Arc<
        Mutex<Vec<Option<crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow>>>,
    >,
    /// 宛先入力ダイアログが確定時に返す「コピー後に検証」のチェック状態（#1387）。既定は `None`。
    pub transfer_dest_verify_answer: Arc<Mutex<Option<bool>>>,
    /// リンク作成の宛先入力ダイアログ（`show_create_link_dialog`）の戻り値（#1342）。`None` を
    /// 積むとキャンセル相当。
    pub create_link_results: Arc<Mutex<VecDeque<Option<CreateLinkDialogResult>>>>,
    /// リンク作成の宛先入力ダイアログに渡された `(タイトル, 初期値, 初期モード)` の記録。
    /// **初期モードまで記録する**のは、呼び出し側が渡した初期値がコンボへ届くことを見るため。
    pub create_link_calls: Arc<Mutex<Vec<(String, String, crate::domain::link::LinkMode)>>>,
}

impl MockDialogService {
    pub fn new() -> Self {
        Self {
            error_calls: Arc::new(Mutex::new(Vec::new())),
            confirm_results: Arc::new(Mutex::new(VecDeque::new())),
            confirm_calls: Arc::new(Mutex::new(Vec::new())),
            rename_results: Arc::new(Mutex::new(VecDeque::new())),
            rename_calls: Arc::new(Mutex::new(Vec::new())),
            delete_confirm_results: Arc::new(Mutex::new(VecDeque::new())),
            delete_confirm_names: Arc::new(Mutex::new(Vec::new())),
            delete_confirm_permanent: Arc::new(Mutex::new(None)),
            delete_confirm_summary: Arc::new(Mutex::new(None)),
            overwrite_results: Arc::new(Mutex::new(VecDeque::new())),
            overwrite_conflicts: Arc::new(Mutex::new(Vec::new())),
            overwrite_hold: Arc::new((Mutex::new(false), std::sync::Condvar::new())),
            overwrite_events: Arc::new(Mutex::new(Vec::new())),
            registered_folder_results: Arc::new(Mutex::new(VecDeque::new())),
            batch_rename_results: Arc::new(Mutex::new(VecDeque::new())),
            batch_rename_items: Arc::new(Mutex::new(Vec::new())),
            batch_rename_presets_in: Arc::new(Mutex::new(Vec::new())),
            batch_rename_presets_out: Arc::new(Mutex::new(None)),
            compare_results: Arc::new(Mutex::new(VecDeque::new())),
            compare_other_path: Arc::new(Mutex::new(None)),
            compare_during_modal: Arc::new(Mutex::new(None)),
            duplicate_options_results: Arc::new(Mutex::new(VecDeque::new())),
            duplicate_options_requests: Arc::new(Mutex::new(Vec::new())),
            sync_preview_results: Arc::new(Mutex::new(VecDeque::new())),
            sync_preview_scan: Arc::new(Mutex::new(None)),
            sync_preview_initial: Arc::new(Mutex::new(None)),
            sync_preview_paths: Arc::new(Mutex::new(None)),
            file_verify_calls: Arc::new(Mutex::new(Vec::new())),
            file_verify_signature_checked: Arc::new(Mutex::new(Vec::new())),
            duplicate_results: Arc::new(Mutex::new(VecDeque::new())),
            duplicate_scan: Arc::new(Mutex::new(None)),
            input_results: Arc::new(Mutex::new(VecDeque::new())),
            input_calls: Arc::new(Mutex::new(Vec::new())),
            duplicate_count_results: Arc::new(Mutex::new(VecDeque::new())),
            progress_rate_texts: Arc::new(Mutex::new(Vec::new())),
            progress_created_totals: Arc::new(Mutex::new(Vec::new())),
            progress_events: Arc::new(Mutex::new(Vec::new())),
            compress_results: Arc::new(Mutex::new(VecDeque::new())),
            compress_calls: Arc::new(Mutex::new(Vec::new())),
            export_list_results: Arc::new(Mutex::new(VecDeque::new())),
            export_list_calls: Arc::new(Mutex::new(Vec::new())),
            checksum_create_results: Arc::new(Mutex::new(VecDeque::new())),
            checksum_create_calls: Arc::new(Mutex::new(Vec::new())),
            bulk_create_results: Arc::new(Mutex::new(VecDeque::new())),
            bulk_create_calls: Arc::new(Mutex::new(Vec::new())),
            checksum_verify_calls: Arc::new(Mutex::new(Vec::new())),
            text_convert_results: Arc::new(Mutex::new(VecDeque::new())),
            text_convert_calls: Arc::new(Mutex::new(Vec::new())),
            similar_sort_results: Arc::new(Mutex::new(VecDeque::new())),
            similar_sort_calls: Arc::new(Mutex::new(Vec::new())),
            export_path_results: Arc::new(Mutex::new(VecDeque::new())),
            export_path_calls: Arc::new(Mutex::new(Vec::new())),
            archive_password_results: Arc::new(Mutex::new(VecDeque::new())),
            archive_password_calls: Arc::new(Mutex::new(Vec::new())),
            archive_password_on_show: Arc::new(Mutex::new(None)),
            split_results: Arc::new(Mutex::new(VecDeque::new())),
            split_calls: Arc::new(Mutex::new(Vec::new())),
            create_dir_results: Arc::new(Mutex::new(VecDeque::new())),
            create_dir_calls: Arc::new(Mutex::new(Vec::new())),
            extract_results: Arc::new(Mutex::new(VecDeque::new())),
            extract_calls: Arc::new(Mutex::new(Vec::new())),
            transfer_dest_results: Arc::new(Mutex::new(VecDeque::new())),
            transfer_dest_calls: Arc::new(Mutex::new(Vec::new())),
            transfer_dest_verify_calls: Arc::new(Mutex::new(Vec::new())),
            transfer_dest_verify_answer: Arc::new(Mutex::new(None)),
            create_link_results: Arc::new(Mutex::new(VecDeque::new())),
            create_link_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn push_input_result(&self, result: Option<String>) {
        self.input_results.lock().unwrap().push_back(result);
    }

    /// 宛先入力ダイアログ（#2017）の戻り値を**名前欄なし**で積む。`None` はキャンセル相当。
    ///
    /// 名前欄まで指定したいテスト（#1473）は
    /// [`push_transfer_dest_result_named`](Self::push_transfer_dest_result_named) を使う。
    pub fn push_transfer_dest_result(&self, result: Option<(String, Option<UnattendedPolicy>)>) {
        self.transfer_dest_results
            .lock()
            .unwrap()
            .push_back(result.map(|(path, policy)| (path, policy, None)));
    }

    /// 宛先入力ダイアログの戻り値を名前欄の文字列つきで積む（#1473）。`None` はキャンセル相当。
    pub fn push_transfer_dest_result_named(&self, result: Option<TransferDestDialogResult>) {
        self.transfer_dest_results.lock().unwrap().push_back(result);
    }

    /// リンク作成の宛先入力ダイアログの戻り値を積む（#1342）。`None` はキャンセル相当。
    pub fn push_create_link_result(&self, result: Option<CreateLinkDialogResult>) {
        self.create_link_results.lock().unwrap().push_back(result);
    }

    /// 新規フォルダー作成ダイアログの戻り値を**「作成後に開かない」で**積む（#1412）。
    /// `None` はキャンセル相当。
    ///
    /// 進入まで指定したいテストは
    /// [`push_create_dir_result_entering`](Self::push_create_dir_result_entering) を使う。
    /// #1483 以前から在るテストが「進入という概念が無かったころ」と同じ書き方で通るように
    /// してある（`push_compress_result` と同じ作法）——そちらは進入を主題にしていない。
    pub fn push_create_dir_result(&self, result: Option<(&str, bool)>) {
        self.push_create_dir_result_entering(
            result.map(|(name, move_selection)| (name, move_selection, false)),
        );
    }

    /// 新規フォルダー作成ダイアログの戻り値を
    /// `(名前, 選択項目を移動するか, 作成後に開くか)` で積む（#1483）。
    pub fn push_create_dir_result_entering(&self, result: Option<(&str, bool, bool)>) {
        self.create_dir_results
            .lock()
            .unwrap()
            .push_back(result.map(|(name, move_selection, enter_created)| {
                (name.to_string(), move_selection, enter_created)
            }));
    }

    /// 圧縮ダイアログの戻り値を**標準レベルで**積む。`None` はキャンセル相当。
    ///
    /// レベルまで指定したいテストは [`push_compress_result_with_level`](Self::push_compress_result_with_level)
    /// を使う。#1454 以前から在るテストが「レベルという概念が無かったころ」と同じ書き方で
    /// 通るようにしてある——そちらは圧縮レベルを主題にしていない。
    pub fn push_compress_result(&self, result: Option<(String, ArchiveFormat, String)>) {
        self.push_compress_result_with_level(
            result.map(|(name, format, password)| {
                (name, format, password, CompressionLevel::default())
            }),
        );
    }

    /// 圧縮ダイアログの戻り値を圧縮レベルまで指定して積む（#1454）。個別圧縮は入っていない
    /// 扱い——それを主題にするテストは
    /// [`push_compress_result_separate`](Self::push_compress_result_separate) を使う。
    pub fn push_compress_result_with_level(
        &self,
        result: Option<(String, ArchiveFormat, String, CompressionLevel)>,
    ) {
        self.compress_results.lock().unwrap().push_back(
            result.map(|(name, format, password, level)| (name, format, password, level, false)),
        );
    }

    /// 「選択項目ごとに個別のアーカイブを作成」にチェックを入れて確定した戻り値を積む（#1478）。
    pub fn push_compress_result_separate(&self, result: Option<(String, ArchiveFormat, String)>) {
        self.compress_results
            .lock()
            .unwrap()
            .push_back(result.map(|(name, format, password)| {
                (name, format, password, CompressionLevel::default(), true)
            }));
    }

    /// 展開先ダイアログの戻り値を積む（#1364）。`None` はキャンセル相当。
    pub fn push_extract_result(&self, result: Option<(&str, bool)>) {
        self.extract_results
            .lock()
            .unwrap()
            .push_back(result.map(|(dest, skip)| (dest.to_string(), skip)));
    }

    /// パスワード入力ダイアログの戻り値を積む（#1397）。`None` はキャンセル相当。
    pub fn push_archive_password_result(&self, result: Option<String>) {
        self.archive_password_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    /// パスワード入力ダイアログを**開いている最中**に走らせる仕掛けを据える（#1961）。
    ///
    /// 答えを返す直前に 1 回走る。製品のモーダルループが未消費の投函をその場で配送する形を
    /// テストから作るための口で、通常は `crate::tests::modal_pump::deliver_pending` を渡す。
    pub fn set_archive_password_on_show(&self, hook: impl Fn() + Send + 'static) {
        *self.archive_password_on_show.lock().unwrap() = Some(Box::new(hook));
    }

    /// 分割ダイアログの戻り値を積む（#868）。`(基底名, サイズ欄の文字列)`。
    pub fn push_split_result(&self, result: Option<SplitDialogResult>) {
        self.split_results.lock().unwrap().push_back(result);
    }

    pub fn push_compare_result(
        &self,
        result: Option<crate::application::folder_compare::CompareCriteria>,
    ) {
        self.compare_results.lock().unwrap().push_back(result);
    }

    /// 比較ダイアログが開いている間に走らせる処理を積む（#2283）。
    pub fn run_during_compare_dialog(
        &self,
        f: impl FnOnce(&mut crate::presentation::windows::window_state::WindowState) + Send + 'static,
    ) {
        *self.compare_during_modal.lock().unwrap() = Some(Box::new(f));
    }

    /// 承認（`Some`＝そのプランで実行）かキャンセル（`None`）を積む。
    pub fn push_sync_preview_result(
        &self,
        result: Option<crate::application::folder_sync::SyncPlan>,
    ) {
        use crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome;
        self.push_sync_preview_outcome(result.map_or(SyncPreviewOutcome::Cancel, |plan| {
            SyncPreviewOutcome::Execute(plan)
        }));
    }

    pub fn push_sync_preview_outcome(
        &self,
        outcome: crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome,
    ) {
        self.sync_preview_results.lock().unwrap().push_back(outcome);
    }

    pub fn push_duplicate_options_result(
        &self,
        result: Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions>,
    ) {
        self.duplicate_options_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    pub fn push_duplicate_result(&self, result: Option<Vec<DeleteTarget>>) {
        self.duplicate_results.lock().unwrap().push_back(result);
    }

    pub fn push_batch_rename_result(
        &self,
        result: Option<crate::application::batch_rename::RenamePlan>,
    ) {
        self.batch_rename_results.lock().unwrap().push_back(result);
    }

    /// 一括リネームダイアログが「プリセットを保存・削除した」ものとして返す一覧を仕込む（#1452）。
    /// 仕込まないと `None`（＝利用者が触っていない）が返る。
    pub fn set_batch_rename_presets_out(
        &self,
        presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
    ) {
        *self.batch_rename_presets_out.lock().unwrap() = Some(presets);
    }

    pub fn push_registered_folder_result(&self, result: RegisteredFolderDialogResult) {
        self.registered_folder_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    pub fn push_overwrite_result(
        &self,
        result: crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice,
    ) {
        self.overwrite_results.lock().unwrap().push_back(result);
    }

    /// 以後の上書き確認ダイアログを開いたままにする（[`overwrite_hold`](Self::overwrite_hold)）。
    pub fn hold_overwrite_dialogs(&self) {
        *self.overwrite_hold.0.lock().unwrap() = true;
    }

    /// 開いたままの上書き確認ダイアログを全部閉じる（以後は即座に戻る）。
    pub fn release_overwrite_dialogs(&self) {
        *self.overwrite_hold.0.lock().unwrap() = false;
        self.overwrite_hold.1.notify_all();
    }

    pub fn push_confirm_result(&self, result: bool) {
        self.confirm_results.lock().unwrap().push_back(result);
    }

    pub fn push_rename_result(&self, result: Option<String>) {
        self.rename_results.lock().unwrap().push_back(result);
    }

    pub fn push_delete_confirm_result(&self, result: bool) {
        self.delete_confirm_results
            .lock()
            .unwrap()
            .push_back(result);
    }
}

impl Default for MockDialogService {
    fn default() -> Self {
        Self::new()
    }
}

impl DialogService for MockDialogService {
    fn show_error_message(&self, _parent: Option<HWND>, _title: &str, _message: &str) {
        self.error_calls
            .lock()
            .unwrap()
            .push((_title.to_string(), _message.to_string()));
    }

    fn show_confirm_dialog(&self, _parent: Option<HWND>, _title: &str, _message: &str) -> bool {
        self.confirm_calls
            .lock()
            .unwrap()
            .push((_title.to_string(), _message.to_string()));
        self.confirm_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(false)
    }
    fn show_input_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_value: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        self.input_calls
            .lock()
            .unwrap()
            .push((title.to_string(), initial_value.to_string()));
        Ok(self.input_results.lock().unwrap().pop_front().flatten())
    }

    fn show_duplicate_name_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_name: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        // 開いたかどうかの判定は既存のテストと同じく `input_calls` を基準にする。
        self.input_calls
            .lock()
            .unwrap()
            .push((title.to_string(), initial_name.to_string()));
        let count = self
            .duplicate_count_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "1".to_string());
        Ok(self
            .input_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(|name| (name, count)))
    }

    fn show_create_dir_dialog(
        &self,
        _parent: HWND,
        title: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        offer_move: bool,
        move_initially_checked: bool,
        enter_initially_checked: bool,
    ) -> anyhow::Result<Option<(String, bool, bool)>> {
        // タイトルと初期値は入力ダイアログと同じ列へ積む。「ダイアログを開いたか」を見る
        // 既存のテスト（読み取り専用ガード）が `input_calls` を基準にしているため。
        self.input_calls
            .lock()
            .unwrap()
            .push((title.to_string(), String::new()));
        self.create_dir_calls.lock().unwrap().push((
            offer_move,
            move_initially_checked,
            enter_initially_checked,
        ));
        let result = self
            .create_dir_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten();
        // 移動を提示していないのにチェックが真で返る組み合わせは実物では起こらない。
        // 進入の行は常に出るので、こちらは積まれた値をそのまま返す。
        Ok(result.map(|(name, move_selection, enter_created)| {
            (name, move_selection && offer_move, enter_created)
        }))
    }

    fn show_compress_dialog(
        &self,
        _parent: HWND,
        _title: &str,
        initial_name: &str,
        initial_format: ArchiveFormat,
        initial_level: CompressionLevel,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<CompressChoice>> {
        self.compress_calls.lock().unwrap().push((
            initial_name.to_string(),
            initial_format,
            initial_level,
        ));
        Ok(self
            .compress_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(|(name, format, password, level, separate)| CompressChoice {
                name,
                format,
                level,
                password,
                separate,
            }))
    }

    fn show_extract_dialog(
        &self,
        _parent: HWND,
        _title: &str,
        initial_value: &str,
        initially_checked: bool,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, bool)>> {
        self.extract_calls
            .lock()
            .unwrap()
            .push((initial_value.to_string(), initially_checked));
        Ok(self.extract_results.lock().unwrap().pop_front().flatten())
    }

    fn show_transfer_dest_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_value: &str,
        initial_policy: Option<UnattendedPolicy>,
        rename_from: Option<&str>,
        initial_verify: Option<
            crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow,
        >,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<
        Option<crate::presentation::dialogs::file_operation_dialog::TransferDestChoice>,
    > {
        self.transfer_dest_calls.lock().unwrap().push((
            title.to_string(),
            initial_value.to_string(),
            initial_policy,
            rename_from.map(str::to_string),
        ));
        self.transfer_dest_verify_calls
            .lock()
            .unwrap()
            .push(initial_verify);
        let verify = *self.transfer_dest_verify_answer.lock().unwrap();
        Ok(self
            .transfer_dest_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(|(dest, policy, new_name)| {
                crate::presentation::dialogs::file_operation_dialog::TransferDestChoice {
                    dest,
                    policy,
                    new_name,
                    verify,
                }
            }))
    }

    fn show_create_link_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_value: &str,
        initial_mode: crate::domain::link::LinkMode,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice>>
    {
        self.create_link_calls.lock().unwrap().push((
            title.to_string(),
            initial_value.to_string(),
            initial_mode,
        ));
        Ok(self
            .create_link_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(|(dest, mode)| {
                crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice { dest, mode }
            }))
    }

    fn show_archive_password_dialog(
        &self,
        _parent: HWND,
        archive_name: &str,
        prompt: crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String> {
        self.archive_password_calls
            .lock()
            .unwrap()
            .push((archive_name.to_string(), prompt));
        // **答えは先に決める。** 仕掛けの中から別のダイアログが開くと、そちらが先に
        // `pop_front` して**積んだ順と尋ねられた順がずれる**（記録は上で済んでいるのに答えだけ
        // 入れ替わる）。取り出してから走らせれば、どちらの順序も積んだ順のままになる。
        let answer = self
            .archive_password_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten();
        // **答えを返す前に**走らせる（#1961）。ここが「モーダルが開いている最中」で、製品では
        // モーダルループが未消費の投函を配送している区間にあたる。ロックは持ったまま入らない
        // ——仕掛けの中から同じモックを触りうる（配送先がまたダイアログを開く）。
        let hook = self.archive_password_on_show.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
            *self.archive_password_on_show.lock().unwrap() = Some(hook);
        }
        answer
    }

    fn show_exclude_pattern_dialog(
        &self,
        _parent: HWND,
        _is_move: bool,
        _initial: &str,
        _history: &[String],
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String> {
        // 閉じた後の処理は `finish_transfer_excluding` を直接呼んで検査する（ダイアログは
        // 投函先の 3 区間でしか開かれず、テストからは通らない）。
        None
    }

    fn show_export_list_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::export_list_dialog::ExportDialogRequest,
        _initial: &crate::application::list_export::ExportOptions,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::list_export::ExportOptions> {
        self.export_list_calls.lock().unwrap().push(request.clone());
        self.export_list_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_bulk_create_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice> {
        self.bulk_create_calls.lock().unwrap().push(request.clone());
        self.bulk_create_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_checksum_create_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice> {
        self.checksum_create_calls
            .lock()
            .unwrap()
            .push(request.clone());
        self.checksum_create_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_checksum_verify_dialog(
        &self,
        _parent: HWND,
        outcome: crate::application::checksum_file::ChecksumVerifyOutcome,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        self.checksum_verify_calls.lock().unwrap().push(outcome);
    }

    fn show_text_convert_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::text_convert_dialog::TextConvertRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice> {
        self.text_convert_calls
            .lock()
            .unwrap()
            .push(request.clone());
        self.text_convert_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_similar_sort_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice> {
        self.similar_sort_calls
            .lock()
            .unwrap()
            .push(request.clone());
        self.similar_sort_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn choose_export_list_path(
        &self,
        _parent: HWND,
        format: crate::application::list_export::ExportFormat,
    ) -> Option<std::path::PathBuf> {
        self.export_path_calls.lock().unwrap().push(format);
        self.export_path_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_split_dialog(
        &self,
        _parent: HWND,
        _title: &str,
        initial_name: &str,
        initial_size: &str,
        size_choices: &[String],
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        self.split_calls.lock().unwrap().push((
            initial_name.to_string(),
            initial_size.to_string(),
            size_choices.to_vec(),
        ));
        Ok(self.split_results.lock().unwrap().pop_front().flatten())
    }

    fn create_progress_dialog(
        &self,
        _parent: HWND,
        total_items: usize,
        job_id: JobId,
        slot: usize,
    ) -> Box<dyn ProgressDialog> {
        self.progress_created_totals
            .lock()
            .unwrap()
            .push(total_items);
        self.progress_events
            .lock()
            .unwrap()
            .push(ProgressEvent::Created { job_id, slot });
        Box::new(MockProgressDialog {
            job_id,
            events: self.progress_events.clone(),
            rate_texts: self.progress_rate_texts.clone(),
        })
    }

    fn show_rename_dialog(
        &self,
        _parent: HWND,
        current_name: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        self.rename_calls
            .lock()
            .unwrap()
            .push(current_name.to_string());
        Ok(self.rename_results.lock().unwrap().pop_front().flatten())
    }

    fn show_batch_rename_dialog(
        &self,
        _parent: HWND,
        items: Vec<(std::path::PathBuf, String)>,
        _fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _metadata_resolver: Option<
            std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
        >,
    ) -> crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome {
        *self.batch_rename_items.lock().unwrap() = items;
        *self.batch_rename_presets_in.lock().unwrap() = presets;
        crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome {
            plan: self
                .batch_rename_results
                .lock()
                .unwrap()
                .pop_front()
                .flatten(),
            presets: self.batch_rename_presets_out.lock().unwrap().take(),
        }
    }

    fn show_folder_compare_dialog(
        &self,
        _parent: HWND,
        other_path: &str,
        _initial: crate::application::folder_compare::CompareCriteria,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_compare::CompareCriteria> {
        *self.compare_other_path.lock().unwrap() = Some(other_path.to_string());
        let during = self.compare_during_modal.lock().unwrap().take();
        if let Some(during) = during {
            let ptr = crate::tests::modal_pump::installed_state()
                .expect("モーダル中の処理は `with_modal_pump` の中で使う");
            // SAFETY: 製品側はモーダル中に `WindowState` を借りていない（#1942 の 3 区間）。
            during(unsafe { &mut *ptr });
        }
        self.compare_results.lock().unwrap().pop_front().flatten()
    }

    fn show_duplicate_options_dialog(
        &self,
        _parent: HWND,
        request: crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions> {
        self.duplicate_options_requests
            .lock()
            .unwrap()
            .push(request);
        self.duplicate_options_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_sync_preview_dialog(
        &self,
        _parent: HWND,
        request: crate::presentation::dialogs::sync_preview_dialog::SyncPreviewRequest<'_>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome {
        *self.sync_preview_initial.lock().unwrap() =
            Some((request.mode, request.options, request.overrides));
        *self.sync_preview_scan.lock().unwrap() = Some(request.scan);
        *self.sync_preview_paths.lock().unwrap() = Some((
            request.source_path.to_string(),
            request.target_path.to_string(),
        ));
        self.sync_preview_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default()
    }

    fn show_file_verify_dialog(
        &self,
        _parent: HWND,
        entries: Vec<crate::application::file_hash::FileHashEntry>,
        signature_checked: bool,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        self.file_verify_calls.lock().unwrap().push(entries);
        self.file_verify_signature_checked
            .lock()
            .unwrap()
            .push(signature_checked);
    }

    fn show_duplicate_dialog(
        &self,
        _parent: HWND,
        scan: crate::application::duplicate_finder::DuplicateScan,
        _root_label: &str,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<Vec<DeleteTarget>> {
        *self.duplicate_scan.lock().unwrap() = Some(scan);
        self.duplicate_results.lock().unwrap().pop_front().flatten()
    }

    fn show_delete_confirm_dialog(
        &self,
        _parent: HWND,
        items: &[String],
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        permanent: bool,
        summary: Option<&str>,
    ) -> bool {
        *self.delete_confirm_names.lock().unwrap() = items.to_vec();
        *self.delete_confirm_permanent.lock().unwrap() = Some(permanent);
        *self.delete_confirm_summary.lock().unwrap() = summary.map(str::to_string);
        self.delete_confirm_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(false)
    }

    fn show_overwrite_confirm_dialog(
        &self,
        _parent: HWND,
        conflict: &crate::domain::job_ui::ConflictInfo,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice {
        self.overwrite_conflicts
            .lock()
            .unwrap()
            .push(conflict.clone());
        self.overwrite_events.lock().unwrap().push("enter");
        {
            let (held, opened) = &*self.overwrite_hold;
            let mut guard = held.lock().unwrap();
            while *guard {
                guard = opened.wait(guard).unwrap();
            }
        }
        self.overwrite_events.lock().unwrap().push("exit");
        self.overwrite_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(
                crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice::Overwrite,
            )
    }

    fn show_registered_folder_dialog(
        &self,
        _parent: HWND,
        _manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _action_label: Option<String>,
    ) -> RegisteredFolderDialogResult {
        self.registered_folder_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((None, false))
    }
}

/// 投入された列挙要求のパスをチャネルへ流す `ListDirectoryNotifier`（#977）。
///
/// `ListDirCompletion` は成功・失敗・キャンセルのいずれでも必ず 1 回届くので、
/// `MockFileSystem` に実体の無いドライブでも「どこへナビゲートしようとしたか」を観測できる。
/// 「遷移したか」を直に見られる唯一の観測点なので、ナビゲーションの結線を確かめるテストは
/// 場所を問わずここを使う（#1483 で 2 つ目の利用者ができたため共有モックへ移した）。
pub struct CapturingListNotifier {
    tx: Mutex<std::sync::mpsc::Sender<crate::domain::virtual_path::VirtualPath>>,
}

impl CapturingListNotifier {
    pub fn new(tx: std::sync::mpsc::Sender<crate::domain::virtual_path::VirtualPath>) -> Self {
        Self { tx: Mutex::new(tx) }
    }
}

impl crate::application::job_manager::ListDirectoryNotifier for CapturingListNotifier {
    fn notify_list_complete(&self, completion: crate::application::job_manager::ListDirCompletion) {
        let _ = self.tx.lock().unwrap().send(completion.path);
    }
}

/// [`CapturingListNotifier`] にペイン番号を添えたもの（#1393）。2 ペインが同時に動くコマンドで
/// 「どのペインがどのパスへ行ったか」を観測する。
pub struct PaneCapturingListNotifier {
    tx: Mutex<std::sync::mpsc::Sender<(usize, crate::domain::virtual_path::VirtualPath)>>,
}

impl PaneCapturingListNotifier {
    pub fn new(
        tx: std::sync::mpsc::Sender<(usize, crate::domain::virtual_path::VirtualPath)>,
    ) -> Self {
        Self { tx: Mutex::new(tx) }
    }
}

impl crate::application::job_manager::ListDirectoryNotifier for PaneCapturingListNotifier {
    fn notify_list_complete(&self, completion: crate::application::job_manager::ListDirCompletion) {
        let _ = self
            .tx
            .lock()
            .unwrap()
            .send((completion.pane_index, completion.path));
    }
}
