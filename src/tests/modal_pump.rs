//! モーダルダイアログの「投函 → 配送」を、テストからウィンドウ無しで同期に回す（#1942）。
//!
//! # なぜ要るか
//!
//! `DialogService` 越しのモーダルを開いていた各操作は、`&mut WindowState` を握ったまま
//! `run_modal_loop` へ入らないよう [`AppMessage::ShowModalDialog`] の投函へ倒した
//! （`tests/modal_dialog_borrow_test.rs` の規約）。配送先は `&mut WindowState` を**引数に
//! 取らず** [`popup_host::state_of`] で借用を取り直すので、`GWLP_USERDATA` に `WindowState`
//! を載せた本物のウィンドウが要る。
//!
//! テストは `HWND(null)` で回っており、そこへ投函しても `PostMessageW` は失敗して何も起き
//! ない——つまり、そのままでは「入口を叩いて結末を見る」テストが全部素通りになる。
//! **ウィンドウを作って解決しない**のは、ユニットテストで Win32 ウィンドウを作る前例が無く、
//! ヘッドレスや並列実行での挙動を新たに抱え込むため。代わりに、経路の両端——投函の口
//! （[`post_app_message`]）と取り直しの口（[`popup_host::state_of`]）——に継ぎ目を置く。
//! `send_key_event_via` が同じ理由で持っている継ぎ目と同じ考え方。
//!
//! # 何を保つか
//!
//! テストが通るのは**製品と同じ経路**（入口が投函 → 配送先が取り直して 3 区間へ割る）で、
//! 「投函したこと」だけを見る薄い検査へ退化しない。差し替えるのは
//!
//! - `state_of` が借用を作る**出どころ**（`GWLP_USERDATA` → 載せておいた生ポインタ）
//! - `ShowModalDialog` の**運び方**（メッセージキュー → この場のキュー）
//!
//! の 2 点だけで、区間の割り方も配送先の中身も製品のものがそのまま走る。
//!
//! # なぜ `#[cfg(test)]` でないのか
//!
//! `tests/` 配下の統合テスト（`window_state_test.rs` の削除経路など）も入口を直に叩く。
//! そこから見えるのは**ライブラリとしてビルドされた** `nextfiler` なので、`#[cfg(test)]` の
//! ものは 1 つも入っていない。この足場を `#[cfg(test)]` にすると、統合テスト側だけが投函の
//! 先を見られず素通りする——`MockDialogService` / `MockFileSystem` がこの `crate::tests` に
//! 置かれて**製品にも入っている**のと同じ理由で、ここへ置く。
//!
//! 製品の経路が負うのは、[`installed_state`] の thread-local を 1 回読むことだけ。載せるのは
//! [`with_modal_pump`] だけで、既定は null——載っていなければ `state_of` も `post_app_message`
//! も従来どおりに動く。
//!
//! # 効く範囲
//!
//! 捕まえるのは [`AppMessage::ShowModalDialog`] と [`AppMessage::NotifyUser`]（#1957）の
//! **2 つだけ**。他のメッセージはこれまでどおり `PostMessageW` へ流す（`HWND(null)` なら
//! 失敗して落ちる）ので、投函の成否を見ている側の挙動は変わらない。
//!
//! # 回してよい投函／いけない投函
//!
//! 配送先は**製品のものがそのまま走る**。差し替えられるのは `DialogService` を通るものだけ
//! （`MockDialogService` が答えを返す）で、それ以外——生の `MessageBoxW`・`IFileDialog`・
//! 自前のウィンドウを作るダイアログ——は**本物の窓が出る**。テストから回すと CI で人が
//! 閉じるまで止まる（#1922 と同じ事故）。
//!
//! **どちらかは [`cannot_pump`] の網羅 `match` が決める**（散文の注意書きでは守れない。
//! 回せない側を回すと [`drain`] が panic するので、ハングではなく赤で気づける）。
//! 回せない配送先を通る入口は、投函の材料を組む純関数の側で固定すること
//! （`treeview_notify_handler::tests::the_login_request_keeps_the_business_split` がその形）。
//!
//! [`popup_host::state_of`]: crate::presentation::windows::window_state::popup_host::state_of
//! [`AppMessage::ShowModalDialog`]: crate::presentation::windows::main_window::app_message::AppMessage::ShowModalDialog
//! [`post_app_message`]: crate::presentation::windows::main_window::app_message::post_app_message

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::HWND;

use crate::presentation::windows::main_window::app_message::{AppMessage, ModalDialogKind};
use crate::presentation::windows::window_state::WindowState;

thread_local! {
    /// [`with_modal_pump`] が載せた `WindowState`。載っていない間は null で、そのときは
    /// `state_of` も `post_app_message` も製品の経路のままになる。
    static STATE: Cell<*mut WindowState> = const { Cell::new(std::ptr::null_mut()) };
    /// 捕まえた投函のキュー。2 つ目は内蔵コマンドの列（#1536）が数えた投函か——製品で
    /// `WPARAM` に付ける印の代わりで、配送したら数を戻す。
    static PENDING: RefCell<Vec<(AppMessage, bool)>> = const { RefCell::new(Vec::new()) };
}

/// 配送を 1 回の [`with_modal_pump`] で回す上限。
///
/// 配送先がまた投函する形（確認 → 実行のように 2 段になるもの）が
/// あるので 1 巡では足りない。無限ループはテストが固まって原因が読めなくなるため、
/// 越えたら panic する。
const MAX_ROUNDS: usize = 8;

/// テストが載せた `WindowState`（載っていなければ `None`）。
///
/// `popup_host::state_of` がこれを先に見る。
pub fn installed_state() -> Option<*mut WindowState> {
    let ptr = STATE.with(|s| s.get());
    (!ptr.is_null()).then_some(ptr)
}

/// 捕まえる対象の投函（`ShowModalDialog` / `NotifyUser`）を捕まえる。対象外か、足場が載って
/// いなければ**そのまま返す**（呼び出し元が製品の経路へ
/// 流し直せるよう、値を落とさない）。
///
/// `post_app_message` がこれを先に見る。
// `AppMessage` は大きい（バリアントが対象や FS を抱える）が、`Box` に包むと
// 捕まえない側——製品の経路——に余分な確保が 1 つ増える。返すのは「投函しなかった元の値」
// なので、そのまま渡して呼び出し元が `PostMessageW` へ流す。
#[allow(clippy::result_large_err)]
pub fn capture(msg: AppMessage, counted: bool) -> Result<(), AppMessage> {
    if !matches!(
        msg,
        AppMessage::ShowModalDialog(_) | AppMessage::NotifyUser(_)
    ) || installed_state().is_none()
    {
        return Err(msg);
    }
    PENDING.with(|q| q.borrow_mut().push((msg, counted)));
    Ok(())
}

/// `state` を載せて `f` を呼び、そこで投函されたモーダル / 通知を配送先へ流す。
///
/// テストからはこう使う——`f` は**これまでどおりの入口の呼び出し**で、投函されたモーダルは
/// 戻る前に配送まで済む:
///
/// ```ignore
/// with_modal_pump(&mut state, |s, w| FileOperationController::handle_delete_paths(s, w));
/// ```
///
/// `f` には `HWND(null)` が渡る。配送先は `state_of` からここに載せた `state` を得るので、
/// ウィンドウは要らない。
///
/// 入れ子は禁止（panic）。載せた生ポインタが二重になると、どちらが生きているか分からなく
/// なるため。
pub fn with_modal_pump<R>(
    state: &mut WindowState,
    f: impl FnOnce(&mut WindowState, HWND) -> R,
) -> R {
    assert!(
        installed_state().is_none(),
        "`with_modal_pump` は入れ子にできない"
    );
    assert!(
        PENDING.with(|q| q.borrow().is_empty()),
        "前回の配送が残っている。`with_modal_pump` の外で `capture` を呼んでいる"
    );

    let window = HWND(std::ptr::null_mut());
    let ptr: *mut WindowState = state;
    STATE.with(|s| s.set(ptr));
    // 載せている間の panic でも必ず降ろす——降ろし損ねると、後続のテストが**別のテストの**
    // `WindowState` を掴む（スレッドローカルはテストスレッドごとに使い回される）。
    // `f` へも**生ポインタから作り直して**渡す。`state` を直に渡すと、そこで作られる `&mut` が
    // 上で取った `ptr` のタグを潰し（Stacked Borrows）、続く `drain` / `state_of` が
    // 無効になったポインタを使う形になる。作り直せば親子関係が揃う。
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ptr` は直前に `&mut WindowState` から作ったもので、この呼び出しの間だけ使う。
        let value = f(unsafe { &mut *ptr }, window);
        drain(window, ptr);
        value
    }));
    STATE.with(|s| s.set(std::ptr::null_mut()));
    PENDING.with(|q| q.borrow_mut().clear());
    match result {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// この配送先を足場から回せないなら、そのバリアント名を返す（#1957）。
///
/// 回せるのは**ダイアログを `DialogService` 越しに開くもの**だけ。テストでは
/// `MockDialogService` が答えを返すので窓は出ない。生の `MessageBoxW`・`IFileDialog::Show`・
/// 自前のウィンドウを作るダイアログは、足場から回すと**本物が出て CI が人の操作待ちで
/// 止まる**（#1922 と同型の事故）。
///
/// **網羅 `match` にしてあるのは、バリアントを足した人にどちら側かを決めさせるため。**
/// 一覧から漏らすと、次に入口を `with_modal_pump` で包んだ人が「テストが返ってこない」で
/// 気づくことになる——散文の注意書きでは守れない。
fn cannot_pump(kind: &ModalDialogKind) -> Option<&'static str> {
    use ModalDialogKind as K;
    match kind {
        // --- `DialogService` 越し（モックが答える）。回してよい。---
        K::ExitConfirm { .. }
        | K::ApplyViewPropsConfirm { .. }
        | K::UnblockConfirm { .. }
        | K::BulkEditConfirm { .. }
        | K::RemoteEditUpload { .. }
        | K::UserCommandPrompt { .. }
        | K::TransferConfirm { .. }
        | K::DuplicateConfirm { .. }
        | K::DeleteConfirm { .. }
        | K::DuplicateName { .. }
        | K::DuplicateResult { .. }
        | K::DuplicateOptions
        // オプションダイアログも保存先の選択も `DialogService` 越し（#1366）。
        | K::ExportList { .. }
        | K::TransferDestination { .. }
        | K::CreateLinks { .. }
        | K::TransferToRegisteredFolder { .. }
        | K::RegisteredFolders
        | K::RenameItem { .. }
        | K::BatchRename { .. }
        | K::CreateDir { .. }
        | K::ExcludeTransfer { .. }
        // 自動仕分けのプレビュー（#1368）も `DialogService` 越し。
        | K::SimilarSort { .. }
        | K::Compress { .. }
        | K::Extract { .. }
        | K::Split { .. }
        | K::Join { .. }
        | K::ArchivePassword { .. }
        | K::ArchivePasswordEntry { .. }
        | K::SyncPreview { .. }
        | K::FileVerify { .. }
        // チェックサムの作成ダイアログ・検証結果も `DialogService` 越し（#1391）。
        | K::ChecksumCreate { .. }
        | K::ChecksumVerify { .. }
        | K::TextConvert { .. }
        // 画像の再エンコードの確認（#2016）も `show_confirm_dialog` 越し。
        | K::ImageReencodeConfirm { .. }
        // ファイル一括作成（#2678）も `DialogService` 越し。
        | K::BulkCreateFiles { .. }
        | K::FolderCompare
        // タブセットの保存（入力+上書き確認）・削除確認（#1396）も `DialogService` 越し。
        | K::TabSetSave
        | K::TabSetDelete(_)
        // タブ名の変更（#1437）も `show_input_dialog` 越し。
        | K::TabRename { .. }
        // 強制切断の確認（#1378）も `show_confirm_dialog` 越し。
        | K::ConfirmForceDisconnect { .. } => None,

        // --- 生の `MessageBoxW`（#1957 で投函へ倒した 2 つ）。---
        K::CloudLoginConfirm(_) => Some("CloudLoginConfirm"),
        K::TagSweepConfirm { .. } => Some("TagSweepConfirm"),

        // --- `IFileDialog::Show`（#1957）。---
        K::SettingsExport => Some("SettingsExport"),
        K::SettingsImport => Some("SettingsImport"),

        // --- 自前のウィンドウを作るダイアログ（`run_modal_loop` を持つ側）。---
        K::Settings => Some("Settings"),
        K::ShortcutHelp => Some("ShortcutHelp"),
        K::About => Some("About"),
        K::NotificationHistory => Some("NotificationHistory"),
        K::OperationLog { .. } => Some("OperationLog"),
        K::UndoHistory => Some("UndoHistory"),
        K::VirtualTrash => Some("VirtualTrash"),
        K::FileTypeSummary { .. } => Some("FileTypeSummary"),
        K::TagManage => Some("TagManage"),
        K::TagRules => Some("TagRules"),
        K::GoTo => Some("GoTo"),
        K::SmbConnect { .. } => Some("SmbConnect"),
        K::SmbConnections => Some("SmbConnections"),
        // OS 標準のネットワークドライブ割り当てダイアログ（`WNetConnectionDialog1W`, #1378）。
        K::MapNetworkDrive { .. } => Some("MapNetworkDrive"),
        K::SftpConnect { .. } => Some("SftpConnect"),
        K::FtpConnect { .. } => Some("FtpConnect"),
        K::WebDavConnect { .. } => Some("WebDavConnect"),
        K::S3Connect { .. } => Some("S3Connect"),
        K::SeafileConnect { .. } => Some("SeafileConnect"),
        K::MegaConnect { .. } => Some("MegaConnect"),
        K::ConnectionsManage => Some("ConnectionsManage"),
        K::CloudManage => Some("CloudManage"),
        K::SharepointSite => Some("SharepointSite"),
        K::TransferReport { .. } => Some("TransferReport"),
        K::AttributeChange { .. } => Some("AttributeChange"),
        K::TimestampChange { .. } => Some("TimestampChange"),

        // --- 自前ポップアップ（`popup_menu::session` のモーダルループ, #1359）。---
        K::TransferCascadeMenu { .. } => Some("TransferCascadeMenu"),
    }
}

/// 溜まった投函を**その場で**配送する（#1961）。
///
/// 製品のモーダルループは `GetMessageW` / `DispatchMessageW` を回すので、**モーダルを開いて
/// いる間に届いた投函はその場で配送される**（`DialogHelper::run_modal_loop`）。この足場の
/// [`drain`] は `f` が戻ってからしか回らないため、そのままでは「1 件目が終わってから 2 件目が
/// 届く」逐次の形しか再現できない。同時に積まれた 2 件（#1961 の実測はこちら）を書くテストは、
/// `MockDialogService` の表示中フックからこれを呼ぶ。
///
/// 足場が載っていなければ何もしない。
pub fn deliver_pending() {
    let Some(state_ptr) = installed_state() else {
        return;
    };
    drain(HWND(std::ptr::null_mut()), state_ptr);
}

/// 溜まった投函を、新しく積まれなくなるまで配送する。
fn drain(window: HWND, state_ptr: *mut WindowState) {
    for _ in 0..MAX_ROUNDS {
        let batch: Vec<(AppMessage, bool)> = PENDING.with(|q| std::mem::take(&mut *q.borrow_mut()));
        if batch.is_empty() {
            return;
        }
        for (msg, counted) in batch {
            use crate::presentation::windows::window_state::CommandSequenceController;
            // 製品の配送（`app_messages::handle`）と同じく、数えた投函は配送の前に比べる値を
            // 控え、配送の後で数を戻して列を見直させる。
            let mark = counted.then(|| unsafe {
                CommandSequenceController::on_counted_modal_opening(window, state_ptr)
            });
            // SAFETY: `state_ptr` は `with_modal_pump` が受け取った `&mut WindowState` 由来で、
            // この呼び出しの間だけ有効。配送先は製品と同じく借用を自分で細切れに持つ。
            unsafe {
                use crate::presentation::windows::main_window::app_messages;
                match msg {
                    AppMessage::ShowModalDialog(kind) => {
                        if let Some(name) = cannot_pump(&kind) {
                            panic!(
                                "`ModalDialogKind::{name}` は `with_modal_pump` で回せない。\
                                 配送先が本物の窓（生の `MessageBoxW` / `IFileDialog` / 自前の\
                                 ダイアログ）を出すので、回すとテストが人の操作待ちで止まる。\
                                 投函の材料を組む純関数の側で固定すること\
                                 （`treeview_notify_handler::tests::the_login_request_keeps_the_business_split`\
                                 がその形）"
                            );
                        }
                        app_messages::open_modal_dialog(window, state_ptr, kind)
                    }
                    AppMessage::NotifyUser(notification) => {
                        app_messages::notify_user(window, state_ptr, notification)
                    }
                    _ => unreachable!("`capture` が受け付けないバリアントがキューに入っている"),
                }
                if let Some(mark) = mark {
                    CommandSequenceController::on_counted_modal_delivered(window, state_ptr, mark);
                }
            }
        }
    }
    panic!("投函の配送が {MAX_ROUNDS} 巡で終わらない。配送先が投函を繰り返している");
}
