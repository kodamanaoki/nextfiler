use crate::presentation::dialogs::duplicate_dialog::DeleteTarget;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW,
};
use windows::core::PCWSTR;

/// 進捗ダイアログ。**UI スレッド専用で、`Send` / `Sync` を要求しない**（#2036）。
///
/// 実装は窓と `Rc<RefCell<…>>` の持ち分を分け合う（`file_progress_dialog`）。`Rc` の参照
/// カウントも `RefCell` の借用状態も**非アトミック**なので、別スレッドから触れば競合になる。
/// ここに `Send + Sync` を足すと、実装側が `unsafe impl` でその嘘を裏書きすることになり、
/// **`Box<dyn ProgressDialog>` を別スレッドへ move して drop するだけの safe なコードで
/// 未定義動作へ到達できる**——`Drop` もクローンも `unsafe` ブロックを通らない。
///
/// 境界が要らないことは実測で確かめてある。`DialogService` のほうは `Arc<dyn DialogService>`
/// で共有されるので `Send + Sync` が要るが、こちらは `WindowState.ui` に `Box<dyn>` で
/// 置かれるだけ。**足し直したくなったら、まず誰がスレッドを跨がせたいのかを見ること。**
pub trait ProgressDialog {
    fn show(
        &mut self,
        title: &str,
        operation: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> anyhow::Result<()>;
    fn set_progress(&self, info: &crate::domain::file_system::ProgressInfo);
    /// 操作ラベル（タイトル行）のテキストを更新する。
    /// Exclusive キューの残り件数が変化したときに呼ぶ。
    fn set_operation_label(&self, text: &str);
    /// 転送速度・残り時間の行を更新する（#904）。まだ推定できない・バイト進捗を持たない
    /// 転送では空文字が渡り、行を空のまま保つ。
    fn set_rate(&self, text: &str);
    /// ダイアログを実際に表示する（最初の進捗が届いたときに呼ぶ）
    fn reveal(&self);
    fn close(&mut self);
}

pub trait DialogService: Send + Sync {
    /// エラーメッセージダイアログを表示する
    fn show_error_message(&self, parent: Option<HWND>, title: &str, message: &str);

    /// 確認ダイアログ (Yes/No) を表示し、Yesなら true を返す
    fn show_confirm_dialog(&self, parent: Option<HWND>, title: &str, message: &str) -> bool;

    /// **他のアプリが前面にいる最中に**出す確認ダイアログ (Yes/No)。Yes なら true（#1458）。
    ///
    /// 外部エディターで保存した直後に出すリモート編集の書き戻しの確認がこれに当たる。利用者が
    /// 触っているのはエディターで、NextFiler は背面にいる——普通に出すと Windows の前面化の
    /// 制限で前に出られず、**エディターの後ろに隠れて「何も出ない」に見える**（実機で確認:
    /// メモ帳で保存しても確認がメモ帳の下に開いていた）。最前面（`MB_TOPMOST`）で出して
    /// 他のアプリの上に見えるようにし、前面化も求める（`MB_SETFOREGROUND`。許されなければ
    /// タスクバーの点滅になる）。
    ///
    /// 既定は [`show_confirm_dialog`](Self::show_confirm_dialog) と同じ（モックが答えを返す）。
    fn show_confirm_dialog_over_other_apps(
        &self,
        parent: Option<HWND>,
        title: &str,
        message: &str,
    ) -> bool {
        self.show_confirm_dialog(parent, title, message)
    }

    /// 入力ダイアログを表示する
    #[allow(clippy::too_many_arguments)]
    fn show_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>>;

    /// フォルダーの場所を打たせる入力ダイアログ（部分展開の展開先など）。[`show_input_dialog`]
    /// と同じダイアログに、サブフォルダーの補完（#2317）を付けて開く。
    ///
    /// 補完はフォルダーエイリアスの親も展開する（#2706）。**確定の値も
    /// `dest_location_or_warn`（エイリアス展開）に通す呼び出し元だけが使うこと**——通さずに
    /// 使うと、候補に出た場所と確定で書く場所が食い違う（#1461）。
    ///
    /// 名前を打たせる用途（リネーム・複製名・タブ名）と入口を分けるのは、補完を場所の入力にだけ
    /// 載せるため。既定の実装は補完の無い [`show_input_dialog`] へ委ねる（テスト用の実装は
    /// 補完を持たないので、記録も同じ入口に集まる）。
    ///
    /// [`show_input_dialog`]: Self::show_input_dialog
    #[allow(clippy::too_many_arguments)]
    fn show_folder_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        self.show_input_dialog(
            parent,
            title,
            initial_value,
            history,
            h_font,
            history_manager,
            registered_folder_manager,
        )
    }

    /// 単一項目の複製の名前入力（#2677）。[`show_input_dialog`] と同じダイアログに複製数の欄を
    /// 1 行足して開き、`(名前, 複製数欄の文字列)` を返す。数の解釈は呼び出し側
    /// （`parse_duplicate_count`）。
    ///
    /// 既定の実装は欄の無い [`show_input_dialog`] へ委ね、複製数は `"1"` を返す（テスト用の実装が
    /// 個別に持たなくても従来の 1 個の複製として振る舞う）。
    ///
    /// [`show_input_dialog`]: Self::show_input_dialog
    #[allow(clippy::too_many_arguments)]
    fn show_duplicate_name_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        Ok(self
            .show_input_dialog(
                parent,
                title,
                initial_name,
                history,
                h_font,
                history_manager,
                registered_folder_manager,
            )?
            .map(|name| (name, "1".to_string())))
    }

    /// 新規フォルダー作成ダイアログを表示する（#1412 / #1483）。
    ///
    /// `show_input_dialog` と別の入口にしてあるのは、「選択項目をこのフォルダーへ移動する」
    /// チェックボックスと Shift+Enter を**新規フォルダー作成にだけ**載せるため。共通の入力
    /// ダイアログへ足すと、リネームや展開先の Enter が修飾キーで別物へ化ける余地ができる。
    ///
    /// `offer_move` が偽なら移動のチェックボックスは出ず、戻り値の 2 つめは常に偽。
    /// `move_initially_checked` は専用コマンドから開いたときに真。
    ///
    /// 「作成後にこのフォルダーを開く」（#1483）の行は**常に出る**。
    /// `enter_initially_checked` は前回の選択（設定 `last_create_dir_enter_created`）で、
    /// 戻り値の 3 つめが確定時のチェック状態。
    #[allow(clippy::too_many_arguments)]
    fn show_create_dir_dialog(
        &self,
        parent: HWND,
        title: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        offer_move: bool,
        move_initially_checked: bool,
        enter_initially_checked: bool,
    ) -> anyhow::Result<Option<(String, bool, bool)>>;

    /// 圧縮ダイアログを表示する（#866 / #1650 / #1454）。アーカイブ名の入力欄に加えて、
    /// 形式選択コンボ・圧縮レベルコンボ・パスワード欄を持つ。
    ///
    /// 戻り値（[`CompressChoice`](crate::presentation::dialogs::file_operation_dialog::CompressChoice)）
    /// はどれも**画面に出ていた値**。手入力の拡張子とコンボが食い違う場合の調停は呼び出し側
    /// （[`ArchiveFormat::resolve_for_name`]）が行う。**パスワードは履歴へ渡らない。**
    #[allow(clippy::too_many_arguments)]
    fn show_compress_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        initial_format: crate::domain::archive_format::ArchiveFormat,
        initial_level: crate::domain::archive_format::CompressionLevel,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CompressChoice>>;

    /// 展開先ダイアログを表示する（#1364）。展開先の入力欄に「書庫の中身が単一のフォルダー
    /// だけなら、その階層を作らない」チェックボックスを 1 行足したもの。
    ///
    /// `show_input_dialog` と別の入口にしてあるのは `show_create_dir_dialog` と同じ理由で、
    /// チェックボックスを**この用途にだけ**載せるため。`initially_checked` は前回の選択
    /// （設定 `last_extract_skip_single_root`）。戻り値の 2 つめは確定時のチェック状態。
    #[allow(clippy::too_many_arguments)]
    fn show_extract_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initially_checked: bool,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, bool)>>;

    /// コピー / 移動の宛先入力ダイアログを表示する（#2017）。宛先の入力欄に「衝突時」コンボ
    /// （その転送 1 回だけの同名衝突の方針）を 1 行足したもの。
    ///
    /// `show_input_dialog` と別の入口にしてあるのは `show_extract_dialog` と同じ理由で、コンボを
    /// **この用途にだけ**載せるため。`initial_policy` は設定 `[file_operations] unattended` の
    /// 現在値。戻り値の 2 つめは確定時に選ばれていた方針（`None`＝確認する）。
    ///
    /// `rename_from` があれば「名前」の行（#1473 別名でコピー / 移動）がコンボの上に並び、
    /// 初期値はその出所名。戻り値の `new_name` は確定時の名前欄の文字列で、行が無ければ `None`
    /// （空や出所と同じ名前の扱いは呼び出し側の規則）。
    #[allow(clippy::too_many_arguments)]
    fn show_transfer_dest_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initial_policy: Option<crate::domain::job_ui::UnattendedPolicy>,
        rename_from: Option<&str>,
        initial_verify: Option<
            crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow,
        >,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<
        Option<crate::presentation::dialogs::file_operation_dialog::TransferDestChoice>,
    >;

    /// リンク作成の宛先入力（#1342）。「種類」コンボと「相対パスで作成」チェックを添える。
    /// `None` はキャンセル。
    #[allow(clippy::too_many_arguments)]
    fn show_create_link_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initial_mode: crate::domain::link::LinkMode,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice>>;

    /// 暗号化書庫のパスワードを尋ねる（#1397 / #2177）。`None` は中断（キャンセル・閉じる）。
    ///
    /// `archive_name` は書庫のファイル名（パスではない）。`prompt` で文言を出し分ける
    /// （[`ArchivePasswordPrompt`](crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt)）。
    /// **入力は履歴へ残さない**ので、`show_input_dialog` とは別の入口にする。
    fn show_archive_password_dialog(
        &self,
        parent: HWND,
        archive_name: &str,
        prompt: crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String>;

    /// 除外してコピー / 移動の除外パターンを尋ねる（#1406）。`None` は中断（キャンセル・閉じる）。
    ///
    /// エディット部は編集可能な COMBOBOX——`history` を上から並べ、`initial` を初期値にする。
    /// 戻り値はエディット部の文字列そのもの（trim しない）。解析（[`ExcludePatterns::parse`]）
    /// と履歴への保存は呼び出し側が行う。
    ///
    /// [`ExcludePatterns::parse`]: crate::domain::exclude_patterns::ExcludePatterns::parse
    fn show_exclude_pattern_dialog(
        &self,
        parent: HWND,
        is_move: bool,
        initial: &str,
        history: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String>;

    /// 一覧エクスポート（#1366）の設定を尋ねる。`None` は中断（キャンセル・閉じる）。
    ///
    /// `request` は押した時点で確定した対象の素性（件数・フォルダーの有無・再帰の可否）で、
    /// `initial` を初期状態にする。
    fn show_export_list_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::export_list_dialog::ExportDialogRequest,
        initial: &crate::application::list_export::ExportOptions,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::list_export::ExportOptions>;

    /// 一覧エクスポート（#1366）の書き出し先を選ばせる（`IFileSaveDialog`）。`None` は中断。
    /// 既存ファイルの上書き確認はこの中で済む。
    fn choose_export_list_path(
        &self,
        parent: HWND,
        format: crate::application::list_export::ExportFormat,
    ) -> Option<std::path::PathBuf>;

    /// 分割ダイアログを表示する（#868）。パートの基底名の入力欄に加えて分割サイズの
    /// **編集可能な**コンボを持つ。
    ///
    /// `size_choices` はドロップダウンに並べるプリセットの表示文字列で、注記の訳文を
    /// 解決済みの状態で渡す（domain はここで i18n へ依存しない）。
    ///
    /// 戻り値は「入力された基底名」と「サイズ欄の文字列」の組。文字列のまま返すのは、
    /// プリセットを選んでも手で打っても同じ 1 本のパーサーで解釈するため。読めない綴りの
    /// 扱いは呼び出し側が決める。
    #[allow(clippy::too_many_arguments)]
    fn show_split_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        initial_size: &str,
        size_choices: &[String],
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>>;

    /// プログレスダイアログを作成する（total_items == 1 のとき単ファイル用ダイアログを返す）。
    ///
    /// `job_id` はキャンセルボタン押下時に対象ジョブを特定するために使う。
    ///
    /// `slot` はカスケード表示の段（#2021）。進捗ダイアログはジョブごとに 1 枚出るので、
    /// 同時に開く 2 枚目以降は親の中央から右下へ段の数だけずらす（0 が中央）。段を決めるのは
    /// 呼び出し側——開いている窓の集合を知っているのは `FileOperationController` だけ。
    fn create_progress_dialog(
        &self,
        parent: HWND,
        total_items: usize,
        job_id: crate::application::job_manager::JobId,
        slot: usize,
    ) -> Box<dyn ProgressDialog>;

    /// リネームダイアログを表示する
    fn show_rename_dialog(
        &self,
        parent: HWND,
        current_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>>;

    /// 一括リネームダイアログを表示する（#935）。実行が選ばれたら算出済みの
    /// [`RenamePlan`](crate::application::batch_rename::RenamePlan) を、名前付きプリセット
    /// （#1452）を保存・削除したならその新しい一覧を返す（両者は独立）。
    ///
    /// `items` は `(パス, 表示名)` の列、`fs` は既存ファイル衝突の判定に使う。
    /// `presets` は設定から読んだプリセットの一覧。`metadata_resolver` はメタデータトークン
    /// （#2573）の値を読むための読み取り口で、ダイアログ自前のワーカーが使う。
    fn show_batch_rename_dialog(
        &self,
        parent: HWND,
        items: Vec<(std::path::PathBuf, String)>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        metadata_resolver: Option<
            std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
        >,
    ) -> crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome;

    /// フォルダー比較マークの条件選択ダイアログを表示する（#861）。
    ///
    /// `other_path` は比較相手（逆ペイン）の表示用パス、`initial` はチェックボックスの初期値。
    /// OK なら選ばれた条件、キャンセルなら `None`。
    fn show_folder_compare_dialog(
        &self,
        parent: HWND,
        other_path: &str,
        initial: crate::application::folder_compare::CompareCriteria,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_compare::CompareCriteria>;

    /// 重複ファイル検索の走査前オプション（探し方と絞り込み）を尋ねる（#1466）。
    ///
    /// OK なら選ばれた [`DuplicateOptions`](crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions)、
    /// キャンセルなら `None`。
    fn show_duplicate_options_dialog(
        &self,
        parent: HWND,
        request: crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions>;

    /// フォルダー同期の実行前プレビューを表示する（#940）。
    ///
    /// `scan` は走査済みの差分（モード非依存）。`initial` は最初に選ばれるモード。実行が
    /// 選ばれたらそのとき表示していた [`SyncPlan`](crate::application::folder_sync::SyncPlan)
    /// をそのまま返し、キャンセルなら `None`。返ったプランがそのまま実行されることで
    /// 「プレビュー＝実行内容」が保たれる。
    fn show_sync_preview_dialog(
        &self,
        parent: HWND,
        scan: crate::application::folder_sync::SyncScan,
        source_path: &str,
        target_path: &str,
        initial: crate::application::folder_sync::SyncMode,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_sync::SyncPlan>;

    /// ファイル検証（#643）の結果を表示する。
    ///
    /// `entries` は `FileHashJob` が計算済みの結果で、ダイアログは表示と照合しかしない
    /// （中で計算しないので固まらない）。閉じるだけなので戻り値は持たない。
    fn show_file_verify_dialog(
        &self,
        parent: HWND,
        entries: Vec<crate::application::file_hash::FileHashEntry>,
        signature_checked: bool,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    );

    /// ファイル一括作成（#2678）の内容を尋ねる。`None` は中断（キャンセル・閉じる）。
    fn show_bulk_create_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice>;

    /// チェックサムファイルの作成（#1391）の設定を尋ねる。`None` は中断（キャンセル・閉じる）。
    fn show_checksum_create_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice>;

    /// チェックサムファイルで検証（#1391）の結果を表示する。`outcome` は `VerifyChecksumJob` が
    /// 確定済みの結果で、ダイアログは表示しかしない。閉じるだけなので戻り値は持たない。
    fn show_checksum_verify_dialog(
        &self,
        parent: HWND,
        outcome: crate::application::checksum_file::ChecksumVerifyOutcome,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    );

    /// テキストの文字コード・改行コード変換（#1369）の設定を尋ねる。`request` は
    /// `AnalyzeTextJob` の判定結果で、ダイアログは読み書きしない。`None` は中断。
    fn show_text_convert_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::text_convert_dialog::TextConvertRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice>;

    /// 似た名前のフォルダーへの自動仕分け（#1368）のプレビューを出し、確定した仕分けを返す。
    /// ダイアログは転送しない。`None` は中断。
    fn show_similar_sort_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice>;

    /// 重複ファイル検索（#879）の結果を表示し、削除が選ばれたら対象の `(パス, 表示名)` を返す。
    ///
    /// `scan` は `DuplicateScanJob` が判定済みの結果で、ダイアログは表示と選択しかしない
    /// （中で読み込みも削除もしないので固まらない）。削除の実行は呼び出し側が既存の削除経路へ
    /// 渡す——確認ダイアログ・ごみ箱・Undo をここで作り直さないため。
    fn show_duplicate_dialog(
        &self,
        parent: HWND,
        scan: crate::application::duplicate_finder::DuplicateScan,
        root_label: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<Vec<DeleteTarget>>;

    /// 削除確認ダイアログを表示する（1件はシンプルなメッセージ、複数件はカスタムダイアログ）
    ///
    /// `permanent` はごみ箱を経由しない恒久削除か（#862）。取り消せない操作であることを
    /// 伝えるため、通常削除とは別の文言を出す。`summary` は条件付き削除（#2240）の見出し。
    /// `Some` なら既定の見出しの代わりに出す。
    fn show_delete_confirm_dialog(
        &self,
        parent: HWND,
        items: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        permanent: bool,
        summary: Option<&str>,
    ) -> bool;

    /// 登録フォルダー一覧ダイアログを表示する。
    /// action_label: 実行ボタンのラベル（None の場合はデフォルト「移動/Go」）
    /// 戻り値: (選ばれたもの or None, 変更があったか)。`action_label` が `Some`（転送先として
    /// 開く）のときだけ［階層から選ぶ…］（`RegisteredFolderPick::Cascade`, #1359）が返りうる。
    fn show_registered_folder_dialog(
        &self,
        parent: HWND,
        manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        action_label: Option<String>,
    ) -> (
        Option<crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick>,
        bool,
    );

    /// 上書き確認ダイアログを表示する（クロスFS コピー・移動用）。
    ///
    /// `conflict` はコピー元・コピー先の比較材料（#801）。取得できなかったフィールドは
    /// `None` のまま渡され、ダイアログがその行を省く。
    fn show_overwrite_confirm_dialog(
        &self,
        parent: HWND,
        conflict: &crate::domain::job_ui::ConflictInfo,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
}

pub struct WindowsDialogService;

/// `MessageBoxW` の Yes/No を出し、Yes なら true。
fn confirm_yes_no(
    parent: Option<HWND>,
    title: &str,
    message: &str,
    style: MESSAGEBOX_STYLE,
) -> bool {
    use crate::utils::windows::to_pcwstr;

    let title_w = to_pcwstr(title);
    let message_w = to_pcwstr(message);

    // SAFETY: 2 つのワイド文字列は NUL 終端で、呼び出しの間は生存している。
    unsafe {
        MessageBoxW(
            parent,
            PCWSTR(message_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            style,
        ) == IDYES
    }
}

impl DialogService for WindowsDialogService {
    fn show_error_message(&self, parent: Option<HWND>, title: &str, message: &str) {
        crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
            parent.unwrap_or_default(),
            title,
            message,
        );
    }

    fn show_confirm_dialog(&self, parent: Option<HWND>, title: &str, message: &str) -> bool {
        confirm_yes_no(parent, title, message, MB_YESNO | MB_ICONQUESTION)
    }

    fn show_confirm_dialog_over_other_apps(
        &self,
        parent: Option<HWND>,
        title: &str,
        message: &str,
    ) -> bool {
        confirm_yes_no(
            parent,
            title,
            message,
            MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND,
        )
    }

    fn show_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show(title, initial_value, history, h_font)
    }

    fn show_folder_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        )
        .with_path_completion(parent)
        // 確定でもエイリアスを展開する宛先ダイアログなので、補完もそろえる（#2706）。
        .with_location_aliases();
        dialog.show(title, initial_value, history, h_font)
    }

    fn show_duplicate_name_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_duplicate(title, initial_name, history, h_font)
    }

    fn show_create_dir_dialog(
        &self,
        parent: HWND,
        title: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        offer_move: bool,
        move_initially_checked: bool,
        enter_initially_checked: bool,
    ) -> anyhow::Result<Option<(String, bool, bool)>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_create_dir(
            title,
            history,
            h_font,
            offer_move,
            move_initially_checked,
            enter_initially_checked,
        )
    }

    fn show_compress_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        initial_format: crate::domain::archive_format::ArchiveFormat,
        initial_level: crate::domain::archive_format::CompressionLevel,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CompressChoice>>
    {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_compress(
            title,
            initial_name,
            initial_format,
            initial_level,
            history,
            h_font,
        )
    }

    fn show_extract_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initially_checked: bool,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, bool)>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        )
        .with_path_completion(parent)
        // 確定でもエイリアスを展開する宛先ダイアログなので、補完もそろえる（#2706）。
        .with_location_aliases();
        dialog.show_extract(title, initial_value, initially_checked, history, h_font)
    }

    fn show_transfer_dest_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initial_policy: Option<crate::domain::job_ui::UnattendedPolicy>,
        rename_from: Option<&str>,
        initial_verify: Option<
            crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow,
        >,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<
        Option<crate::presentation::dialogs::file_operation_dialog::TransferDestChoice>,
    > {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        )
        .with_path_completion(parent)
        // 確定でもエイリアスを展開する宛先ダイアログなので、補完もそろえる（#2706）。
        .with_location_aliases();
        dialog.show_transfer_dest(
            title,
            initial_value,
            initial_policy,
            rename_from,
            initial_verify,
            history,
            h_font,
        )
    }

    fn show_create_link_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initial_mode: crate::domain::link::LinkMode,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice>>
    {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        )
        .with_path_completion(parent)
        // 確定でもエイリアスを展開する宛先ダイアログなので、補完もそろえる（#2706）。
        .with_location_aliases();
        dialog.show_create_link(title, initial_value, initial_mode, history, h_font)
    }

    fn show_archive_password_dialog(
        &self,
        parent: HWND,
        archive_name: &str,
        prompt: crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String> {
        crate::presentation::dialogs::archive_password_dialog::ArchivePasswordDialog::new(parent)
            .show(archive_name, prompt, h_font)
    }

    fn show_exclude_pattern_dialog(
        &self,
        parent: HWND,
        is_move: bool,
        initial: &str,
        history: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String> {
        crate::presentation::dialogs::exclude_pattern_dialog::ExcludePatternDialog::new(parent)
            .show(is_move, initial, history, h_font)
    }

    fn show_export_list_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::export_list_dialog::ExportDialogRequest,
        initial: &crate::application::list_export::ExportOptions,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::list_export::ExportOptions> {
        crate::presentation::dialogs::export_list_dialog::ExportListDialog::new(parent)
            .show(request, initial, h_font)
    }

    fn choose_export_list_path(
        &self,
        parent: HWND,
        format: crate::application::list_export::ExportFormat,
    ) -> Option<std::path::PathBuf> {
        crate::presentation::dialogs::export_list_dialog::choose_export_path(parent, format)
    }

    fn show_split_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        initial_size: &str,
        size_choices: &[String],
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_with_size(
            title,
            initial_name,
            initial_size,
            size_choices,
            history,
            h_font,
        )
    }

    fn create_progress_dialog(
        &self,
        parent: HWND,
        total_items: usize,
        job_id: crate::application::job_manager::JobId,
        slot: usize,
    ) -> Box<dyn ProgressDialog> {
        if total_items == 1 {
            Box::new(
                crate::presentation::dialogs::file_progress_dialog::SingleFileProgressDialog::new(
                    parent, job_id, slot,
                ),
            )
        } else {
            Box::new(
                crate::presentation::dialogs::file_progress_dialog::MultiFileProgressDialog::new(
                    parent, job_id, slot,
                ),
            )
        }
    }

    fn show_rename_dialog(
        &self,
        parent: HWND,
        current_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        let title = crate::fl!("toolbar-rename");
        // 汎用の入力ダイアログ（`show_input_dialog`）ではなくリネーム専用の入口を通す——補助
        // ボタンと `Alt+F/W/E`（#2676）を、複製名・タブ名などの入力へは出さないため。
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_rename(&title, current_name, history, h_font)
    }

    fn show_batch_rename_dialog(
        &self,
        parent: HWND,
        items: Vec<(std::path::PathBuf, String)>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        metadata_resolver: Option<
            std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
        >,
    ) -> crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome {
        crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialog::show(
            parent,
            items,
            fs,
            presets,
            h_font,
            metadata_resolver,
        )
    }

    fn show_folder_compare_dialog(
        &self,
        parent: HWND,
        other_path: &str,
        initial: crate::application::folder_compare::CompareCriteria,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_compare::CompareCriteria> {
        let dialog =
            crate::presentation::dialogs::folder_compare_dialog::FolderCompareDialog::new(parent);
        dialog
            .show(other_path, initial, h_font)
            .inspect_err(|e| log::error!("フォルダー比較ダイアログの表示に失敗: {e}"))
            .ok()
            .flatten()
    }

    fn show_duplicate_options_dialog(
        &self,
        parent: HWND,
        request: crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions> {
        crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsDialog::new(parent)
            .show(request, h_font)
            .inspect_err(|e| log::error!("重複検索オプションダイアログの表示に失敗: {e}"))
            .ok()
            .flatten()
    }

    fn show_sync_preview_dialog(
        &self,
        parent: HWND,
        scan: crate::application::folder_sync::SyncScan,
        source_path: &str,
        target_path: &str,
        initial: crate::application::folder_sync::SyncMode,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_sync::SyncPlan> {
        crate::presentation::dialogs::sync_preview_dialog::SyncPreviewDialog::new(parent)
            .show(scan, source_path, target_path, initial, h_font)
            .inspect_err(|e| log::error!("同期プレビューダイアログの表示に失敗: {e}"))
            .ok()
            .flatten()
    }

    fn show_file_verify_dialog(
        &self,
        parent: HWND,
        entries: Vec<crate::application::file_hash::FileHashEntry>,
        signature_checked: bool,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        if let Err(e) = crate::presentation::dialogs::file_verify_dialog::FileVerifyDialog::new(
            parent,
        )
        .show(entries, signature_checked, h_font)
        {
            log::error!("ファイル検証ダイアログの表示に失敗: {e}");
        }
    }

    fn show_bulk_create_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice> {
        crate::presentation::dialogs::bulk_create_dialog::BulkCreateDialog::new(parent)
            .show(request, h_font)
    }

    fn show_checksum_create_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice> {
        crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateDialog::new(parent)
            .show(request, h_font)
    }

    fn show_text_convert_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::text_convert_dialog::TextConvertRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice> {
        crate::presentation::dialogs::text_convert_dialog::TextConvertDialog::new(parent)
            .show(request, h_font)
    }

    fn show_similar_sort_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice> {
        crate::presentation::dialogs::similar_sort_dialog::SimilarSortDialog::new(parent)
            .show(request, h_font)
    }

    fn show_checksum_verify_dialog(
        &self,
        parent: HWND,
        outcome: crate::application::checksum_file::ChecksumVerifyOutcome,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        if let Err(e) =
            crate::presentation::dialogs::checksum_verify_dialog::ChecksumVerifyDialog::new(parent)
                .show(outcome, h_font)
        {
            log::error!("チェックサム検証ダイアログの表示に失敗: {e}");
        }
    }

    fn show_duplicate_dialog(
        &self,
        parent: HWND,
        scan: crate::application::duplicate_finder::DuplicateScan,
        root_label: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<Vec<DeleteTarget>> {
        crate::presentation::dialogs::duplicate_dialog::DuplicateDialog::new(parent)
            .show(scan, root_label, h_font)
            .inspect_err(|e| log::error!("重複ファイルダイアログの表示に失敗: {e}"))
            .ok()
            .flatten()
    }

    fn show_delete_confirm_dialog(
        &self,
        parent: HWND,
        items: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        permanent: bool,
        summary: Option<&str>,
    ) -> bool {
        if items.is_empty() {
            return false;
        }
        let dialog =
            crate::presentation::dialogs::delete_confirm_dialog::DeleteConfirmDialog::new(parent);
        dialog.show(items, h_font, permanent, summary)
    }

    fn show_registered_folder_dialog(
        &self,
        parent: HWND,
        manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        action_label: Option<String>,
    ) -> (
        Option<crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick>,
        bool,
    ) {
        let dialog =
            crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderDialog::new(
                parent,
            );
        dialog.show(manager, h_font, action_label)
    }

    fn show_overwrite_confirm_dialog(
        &self,
        parent: HWND,
        conflict: &crate::domain::job_ui::ConflictInfo,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice {
        let dialog =
            crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteConfirmDialog::new(
                parent,
            );
        dialog.show(conflict, h_font, show_all_buttons)
    }
}
