use super::WindowState;
use crate::domain::FileItem;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileTimestamps, TimestampKinds, TimestampSupport};
use crate::domain::timestamp_shift::TimestampShift;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::property_dialog::PropertyDialog;
use crate::presentation::dialogs::timestamp_dialog::{TimestampChangeSpec, TimestampDialog};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::undo_controller::{
    AttrChangeItem, JobHistoryContext, OperationRecord, TimestampChangeItem,
};
use crate::presentation::windows::window_state::{
    FileOperationController, NavigationController, OpLabel, TreeController,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// モーダルダイアログの要求を投函する（#1940）。
///
/// この controller の入口はどれも `&mut WindowState` を握っているので、そこで開いてはいけない。
fn post_modal(
    window: HWND,
    kind: crate::presentation::windows::main_window::app_message::ModalDialogKind,
) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    post_app_message(window, AppMessage::ShowModalDialog(kind));
}

use crate::presentation::windows::main_window::app_message::ModalDialogKind;

pub struct FilePropertiesController;

impl FilePropertiesController {
    /// カーソル行のプロパティシートを開く（`I` / `IDM_FILE_INFO`）。
    ///
    /// **`..`（`ParentDir`）にカーソルがあるときは何もしない**（#1113）。`..` の `FileItem` は
    /// **path が親フォルダー自身**（`local_filesystem/query.rs` の合成）なので、そのまま渡すと
    /// 「`..` のプロパティ」ではなく**カレントの親フォルダーのプロパティ**が開く。読み取り専用で
    /// データ被害は無いが、インラインリネーム（`start_inline_rename_at`）・一括リネーム（#935）・
    /// 属性/日時（[`Self::collect_targets`]）・削除（#862）・複製（#1103）と同じく入口で落とす。
    ///
    /// パス指定版の入口（ツリーの `IDM_TREE_INFO` = [`Self::handle_show_tree_properties`] /
    /// IPC の `ShowItemProperties` = [`Self::handle_show_arg_properties`]）は `..` を経由
    /// しないので、ガードはこちらの入口だけでよい。
    ///
    /// 開く FS は**そのペインの現在 FS**（従来はペインに関わらず `services.file_system` ＝
    /// ローカル固定だった, #1123）。
    pub fn handle_show_file_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let path = NavigationController::get_focused_item(state, pane_index)
            .filter(|item| item.file_type != crate::domain::FileType::ParentDir)
            .map(|item| item.path.clone());
        let fs = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.get_current_fs());

        if let (Some(path), Some(fs)) = (path, fs) {
            Self::show_path_properties(state, &fs, path, window);
        }
    }

    /// ツリーで選択中のノードのプロパティシートを開く（`I` / `IDM_TREE_INFO`）。
    ///
    /// ツリーはペインの現在地とは独立に別 FS のノードを指せるため、FS はアクティブペインの
    /// 現在 FS ではなく**そのノードの `VirtualPath` から解決**する（#1123）。
    pub fn handle_show_tree_properties(state: &mut WindowState, window: HWND) {
        let Some(vpath) = TreeController::get_tree_selected_vpath(state) else {
            return;
        };
        Self::show_vpath_properties(state, vpath, window);
    }

    /// 外部から渡されたパスのプロパティシートを開く（IPC `ShowItemProperties`）。
    ///
    /// `IpcCommand` は搬送形式に `PathBuf` を使うが中身はローカル物理パスとは限らないので、
    /// 他の IPC コマンドと同じ [`virtual_path_from_arg`](crate::infrastructure::single_instance::virtual_path_from_arg)
    /// でスキーム付きパスを解いてから FS を決める（#1078 / #1123）。
    ///
    /// アーカイブ成分の判定（#1199）は実体を見るため、アクティブペインのルーター経由の述語を
    /// 渡す。借用を先に畳んでから `show_vpath_properties`（`&mut WindowState`）へ進む。
    pub fn handle_show_arg_properties(state: &mut WindowState, path: &Path, window: HWND) {
        let vpath = {
            let active_idx = state.ui.pane_manager.active_pane_index();
            let nav = &state.ui.pane_manager.panes[active_idx]
                .active_tab()
                .navigator;
            crate::infrastructure::single_instance::virtual_path_from_arg(path, |vp| {
                nav.is_archive_file(vp)
            })
        };
        Self::show_vpath_properties(state, vpath, window);
    }

    /// `VirtualPath` の指す場所の FS を解決してからプロパティシートを開く。
    ///
    /// 解決はアクティブペインの `Navigator`（＝`FileSystemRouter`）に委ねる。ルーターはパスの
    /// スキームだけで FS を選ぶので、ペインの現在地がどこであっても結果は変わらない。
    fn show_vpath_properties(state: &mut WindowState, vpath: VirtualPath, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let resolved = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&vpath);
        match resolved {
            // FS へ渡すのは境界形（アーカイブなら内部パス、SharePoint なら生 URL 等）。#963
            Ok(fs) => Self::show_path_properties(state, &fs, vpath.fs_boundary_path(), window),
            Err(e) => Self::notify_error(window, &e),
        }
    }

    /// 指定 FS の能力で OS のプロパティシートを開く（3 入口の合流点）。
    ///
    /// シェル能力を持たない FS（クラウド / 接続型 / アーカイブ内）では**無反応にせず**
    /// 非対応を toast で知らせ、起動に失敗したときも握り潰さず通知する（#1123）。
    fn show_path_properties(
        state: &mut WindowState,
        fs: &Arc<dyn FileSystem>,
        path: PathBuf,
        window: HWND,
    ) {
        let Some(shell_fs) = fs.as_shell_actionable() else {
            Self::toast_warn(state, crate::fl!("toast-properties-unsupported"));
            return;
        };
        if let Err(e) = shell_fs.show_properties(&path, Some(window.0 as isize)) {
            Self::notify_error(window, &e);
        }
    }

    /// 属性変更ダイアログ（A キー, #939）。複数選択したローカル項目の属性（読み取り専用/隠し/
    /// システム/アーカイブ/インデックス対象外/圧縮/暗号化、#1464）を 3 状態で一括変更する。
    /// 属性を持たない FS（クラウド/アーカイブ）では toast で通知して開かない。
    pub fn handle_show_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let Some((active_fs, items)) = Self::collect_targets(state, pane_index) else {
            LayoutController::restore_focus(state);
            return;
        };
        Self::apply_attribute_change(state, active_fs, items, window);
    }

    /// ツリーで選択中のノードの属性変更ダイアログを開く（`A` / `IDM_TREE_ATTRIBUTES`, #1620）。
    /// 以前はハンドラーが空スタブで、キーを消費したうえで何も起きなかった（#1527 と同型の穴）。
    ///
    /// リスト版（[`Self::handle_show_properties`]）との違いは**対象の決め方だけ**で、能力判定・
    /// ダイアログ・ジョブ投入・Undo 記録は同じ [`Self::apply_attribute_change`] を通る。
    ///
    /// ダイアログは現在の属性を初期値に取らない（3 状態チェックボックスの初期状態は常に
    /// 「変更しない」）ので、[`Self::tree_old_attributes`] で問い合わせるのは **Undo の旧属性**
    /// のためだけ。
    ///
    /// 対象外は 2 段。疑似ノード（セクション見出し・クラウド疑似ルート）は [`Self::tree_target`]
    /// が、**実ドライブのルート**（`C:\`）はこの関数が落とす。どちらも警告トーストで返す。
    pub fn handle_show_tree_attributes(state: &mut WindowState, window: HWND) {
        let Some((fs, path)) =
            Self::tree_target(state, window, crate::fl!("toast-attr-unsupported"))
        else {
            return;
        };
        // ルート（`C:\` のようなドライブ直下）は対象にしない。ツリーには実ドライブのノードが
        // 並ぶので、疑似ルートのガードだけでは素通りする。理由は 2 つあり、どちらも実測:
        //
        // - **旧属性を取れない**。`FindFirstFileW(r"C:\")` は `ERROR_FILE_NOT_FOUND` を返す仕様で、
        //   ルートを検索できない（`local_filesystem::tests::get_item_cannot_read_a_drive_root`
        //   で固定）。旧属性の唯一の供給元が落ちる以上、この入口では始められない。
        // - **書けても書かせない**。`GetFileAttributesW(r"C:\")` は `0x16`
        //   ＝ `HIDDEN | SYSTEM | DIRECTORY` を返す。これを編集させるとドライブ自身の隠し/システム
        //   属性を書き換えることになり、#1571 で「ドライブの実属性は素通ししない」（`0x16` を
        //   そのまま使うと一覧からドライブが消える）と決めた方針に反する。
        //
        // エラー通知ではなく非対応トーストで返すのは、これが「失敗」ではなく仕様上の対象外だから。
        // `file_name()` が無いこととルートであることは同値なので、ダイアログの対象ラベルの取得と
        // 同じ 1 か所で判定する（別々に書くと片方だけ条件がずれる）。
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
            Self::toast_warn(state, crate::fl!("toast-attr-unsupported"));
            return;
        };
        let attributes = match Self::tree_old_attributes(&fs, &path) {
            Ok(a) => a,
            Err(e) => {
                Self::notify_error(window, &e);
                return;
            }
        };
        // ツリーに並ぶのはフォルダー相当のノード。`file_type` はこの先の経路では使わない。
        // **対象のパスは解決済みの境界形のまま**にし、`get_item` が返した形へは差し替えない
        // （#1545 / #963）。属性が `None` になるのは非対応 FS のときだけで、その場合は合流点の
        // 能力判定がトーストで止めるためこの値は使われない。
        let item = FileItem::new(
            name,
            path,
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            attributes.unwrap_or(0),
        );
        Self::apply_attribute_change(state, fs, vec![item], window);
    }

    /// ツリー対象の**旧属性**を求める（#1620）。取れないときは `Err`＝操作を始めない。
    ///
    /// 問い合わせるのは属性変更に対応する FS（＝ローカル FS とローカル基底の検索 FS）だけ。
    /// 非対応 FS はこの先の能力照会でトーストになるだけなので、余計な往復（クラウドなら通信、
    /// SMB なら UI スレッドのブロック）を投げない。
    ///
    /// **ツリーには `FileItem` が無いので、ここが旧属性の唯一の供給元**。取れないまま進むと
    /// `old_attributes` に 0 を積むしかなく、[`OperationRecord::is_undoable`] は属性側の旧値を
    /// 見ない（ビット集合に「空」を表す値が無いため, #1621）ので、その `Z` は**全属性クリアを
    /// 書き戻す**——日時側のような黙った no-op ではなく、能動的な破壊になる。取得失敗は握り潰さず
    /// 通知して中止する。
    fn tree_old_attributes(fs: &Arc<dyn FileSystem>, path: &Path) -> Result<Option<u32>, AppError> {
        let supported = fs
            .as_writable()
            .is_some_and(|w| w.supports_attribute_change());
        if !supported {
            return Ok(None);
        }
        Ok(Some(fs.get_item(path)?.attributes))
    }

    /// 属性変更の合流点。対象（`items`）と FS はリスト / ツリーそれぞれの入口が決め、ここから先
    /// （能力判定・ダイアログ・ジョブ投入・Undo 記録）は共通（#1620）。
    fn apply_attribute_change(
        state: &mut WindowState,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
        window: HWND,
    ) {
        let supported = active_fs
            .as_writable()
            .is_some_and(|w| w.supports_attribute_change());
        if !supported {
            Self::toast_warn(state, crate::fl!("toast-attr-unsupported"));
            return;
        }
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        // **ダイアログはここで開かず投函する**（#1940）。この関数は `&mut WindowState` を
        // 握っており、`run_modal_loop` はその借用と重なる。対象（`items`）は押した時点で
        // 確定させるので、そのまま連れていく。開くのは [`Self::open_attribute_change`]。
        post_modal(
            window,
            ModalDialogKind::AttributeChange { active_fs, items },
        );
    }

    /// 属性変更ダイアログを開く（[`ModalDialogKind::AttributeChange`] の配送先, #1940）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントだけを**値で**取る（対象は投函元が確定させている）。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、ジョブ投入と Undo 記録へ進む。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_attribute_change(
        window: HWND,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // 区間 1。
        let target_label = if items.len() == 1 {
            items[0].name.clone()
        } else {
            crate::fl!("dialog-attr-target-multiple", count = items.len())
        };
        let Some(h_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };

        // 区間 2。
        let dialog = PropertyDialog::new(window);
        let result = dialog.show(&target_label, h_font);

        // 区間 3。
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Ok(Some(change)) = result else {
            LayoutController::restore_focus(state);
            return;
        };
        if change.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // 各項目の新属性は現在の属性に付与/解除マスクを適用して求める。旧属性は Undo に使う。
        // ジョブへは変更ビットの mask も渡し、適用時の実属性とマージさせる（#1464）。
        let mut undo_items = Vec::with_capacity(items.len());
        let mut entries: Vec<(PathBuf, u32, u32)> = Vec::with_capacity(items.len());
        let mask = change.set_mask | change.clear_mask;
        for item in &items {
            let old = item.attributes;
            let new = (old | change.set_mask) & !change.clear_mask;
            undo_items.push(AttrChangeItem {
                path: item.path.clone(),
                old_attributes: old,
                new_attributes: new,
            });
            entries.push((item.path.clone(), new, mask));
        }

        // 途中キャンセル・部分失敗でも「実際に適用できた分」だけが履歴へ載るよう、専用の
        // ForwardBulkChange 文脈で登録する（#939）。
        let record = OperationRecord::SetAttributes {
            fs: active_fs.clone(),
            items: undo_items,
        };
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-change-attributes")));
        FileOperationController::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardBulkChange(record)),
            |jm| jm.request_change_attributes(entries, active_fs),
        );
        LayoutController::restore_focus(state);
    }

    /// タイムスタンプ変更ダイアログ（T キー, #939）。複数選択した項目の作成/更新/アクセス日時を
    /// 個別に「変更する/しない」指定して一括変更する。FS の対応範囲（ローカル=3 種, GD=更新のみ,
    /// その他=非対応）に応じて日時フィールドを無効化する。
    pub fn handle_update_timestamp(state: &mut WindowState, pane_index: usize, window: HWND) {
        let Some((active_fs, items)) = Self::collect_targets(state, pane_index) else {
            LayoutController::restore_focus(state);
            return;
        };
        let focused = NavigationController::get_focused_item(state, pane_index);
        Self::apply_timestamp_change(state, active_fs, items, focused, window);
    }

    /// ツリーで選択中のノードのタイムスタンプ変更ダイアログを開く（`T` / `IDM_TREE_TIMESTAMP`,
    /// #1527）。以前はアームが空で、キーを消費したうえで何も起きなかった。
    ///
    /// リスト版（[`Self::handle_update_timestamp`]）との違いは**対象の決め方だけ**で、能力判定・
    /// ダイアログ・ジョブ投入・Undo 記録は同じ [`Self::apply_timestamp_change`] を通る。
    /// reparse point をリンク自体として扱うガード（#1402）も FS 側の収束点
    /// （`local_filesystem::crud::update_timestamps` の `FILE_FLAG_OPEN_REPARSE_POINT`）に
    /// あるので、入口が 1 つ増えても効き続ける（#1274）。
    pub fn handle_update_tree_timestamp(state: &mut WindowState, window: HWND) {
        let Some((fs, path)) =
            Self::tree_target(state, window, crate::fl!("toast-timestamp-unsupported"))
        else {
            return;
        };
        // ツリーは `FileItem` を持たないので、ダイアログ初期値と Undo の旧値に使う
        // `last_modified` を FS から取る。**対象のパスは解決済みの境界形のまま**にし、
        // `get_item` が返した形へは差し替えない（#1545 / #963）。
        let last_modified = match Self::tree_old_modified(&fs, &path) {
            Ok(t) => t,
            Err(e) => {
                Self::notify_error(window, &e);
                return;
            }
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        // ツリーに並ぶのはフォルダー相当のノード。`name` / `file_type` はこの先の経路
        // （ダイアログ・ジョブ・Undo レコード）では使わない。
        let item = FileItem::new(
            name,
            path,
            crate::domain::file_system::FileType::Directory,
            0,
            last_modified,
            0,
        );
        Self::apply_timestamp_change(state, fs, vec![item.clone()], Some(item), window);
    }

    /// ツリー対象の**旧更新日時**を求める（#1527）。取れないときは `Err`＝操作を始めない。
    ///
    /// 問い合わせるのは「更新日時だけ対応」の FS（Google Drive）に限る。3 種対応（ローカル）は
    /// [`Self::prefill_timestamps`] / [`Self::capture_old_timestamps`] が `read_timestamps` で
    /// 実値を読むので不要、非対応 FS はこの先の能力照会でトーストになるだけなので、いずれも
    /// 余計な往復（クラウドなら通信、SMB なら UI スレッドのブロック）を投げない。
    ///
    /// **`ModifiedOnly` の FS では、ここが旧値の唯一の供給元**——`read_timestamps` を実装して
    /// いるのはローカル FS だけなので、`capture_old_timestamps` のフォールバック
    /// （`item.last_modified`）もこの値になる。取れないまま進むと旧日時の無い
    /// `UpdateTimestamps` レコードが積まれる。それは
    /// [`OperationRecord::is_undoable`] が非可逆と判定する（#1621）ので黙った no-op にはならないが、
    /// **ツリーの対象は 1 件なので、進めば「変更はできたが取り消せない操作」にしかならない**。
    /// 変更した後に `Z` で断られるより、始める前に通知して中止するほうがましなので握り潰さない。
    /// リスト版は対象が複数で、旧値を取れた項目まで巻き込んで止めるのは行き過ぎなため、記録は
    /// 残して可逆性だけ落とす（#541 の「統一履歴に全記録・可逆なものだけ Undo」）。
    fn tree_old_modified(
        fs: &Arc<dyn FileSystem>,
        path: &Path,
    ) -> Result<Option<std::time::SystemTime>, AppError> {
        let support = fs
            .as_writable()
            .map(|w| w.timestamp_change_support())
            .unwrap_or(TimestampSupport::None);
        if !matches!(support, TimestampSupport::ModifiedOnly) {
            return Ok(None);
        }
        let item = fs.get_item(path)?;
        match item.last_modified {
            Some(t) => Ok(Some(t)),
            // 更新日時を変えられると宣言しながら現在値を返さない FS。旧値を作れないので進めない。
            None => Err(AppError::Unsupported),
        }
    }

    /// ツリー選択ノードの (FS, **FS 境界形**パス) を一組で返す（#1545）。対象が無い / 疑似ノード /
    /// FS を解決できないときは `None`。
    ///
    /// 対象・FS・パス形は必ず一組で決める。だから**どちらも 1 つの `VirtualPath` から導く**——
    /// 選択を 2 度読んで別々に取ると、その間に選択が動いたときパスと FS が食い違う。
    /// `TreeController::get_tree_selected_path` の返す `to_path_buf()` は表示・ログ用のロッシー形で、
    /// 接続型では正規 URL、アーカイブでは `書庫.zip\内部パス` になる。そのまま FS へ渡すと #870 の
    /// 取り違えになり、接続型では `debug_assert_server_path`（#963）が鳴るため、FS へ渡してよいのは
    /// [`VirtualPath::fs_boundary_path`] だけ。FS もアクティブペインのカレントではなくノードの
    /// `VirtualPath` から解決する（ツリーはペインと別の場所を指せる, #1123）。
    ///
    /// セクション見出し（`drives://` / `cloud://` / `pinned://`）とクラウド疑似ルートは実体を
    /// 持たないので、FS の能力判定へ進む前に落とす。ここで弾かないとローカル FS へ解決され、
    /// `pinned://` のような文字列を対象にダイアログが開いてしまう。ごみ箱・アーカイブ内・検索
    /// 結果・非対応のクラウドは FS の能力照会（`timestamp_change_support` /
    /// `supports_attribute_change`）で落ちるので、合流点（[`Self::apply_timestamp_change`] /
    /// [`Self::apply_attribute_change`]）の判定が同じトーストで拾う。
    ///
    /// `unsupported_message` は疑似ノードを弾いたときのトースト文言。入口ごとに違うのはこれだけで、
    /// 対象の決め方そのものは共有する（#1620）。
    fn tree_target(
        state: &mut WindowState,
        window: HWND,
        unsupported_message: String,
    ) -> Option<(Arc<dyn FileSystem>, PathBuf)> {
        let vpath = TreeController::get_tree_selected_vpath(state)?;
        if crate::presentation::windows::window_state::tree_controller::is_pseudo_root_vpath(&vpath)
        {
            Self::toast_warn(state, unsupported_message);
            return None;
        }

        let active_idx = state.ui.pane_manager.active_pane_index();
        let resolved = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&vpath);
        match resolved {
            Ok(fs) => Some((fs, vpath.fs_boundary_path())),
            Err(e) => {
                Self::notify_error(window, &e);
                None
            }
        }
    }

    /// タイムスタンプ変更の合流点。対象（`items`）と FS はリスト / ツリーそれぞれの入口が決め、
    /// ここから先（能力判定・ダイアログ・ジョブ投入・Undo 記録）は共通。
    ///
    /// `focused` はダイアログ初期値の由来（リストはカーソル行、ツリーは選択ノードそのもの）。
    fn apply_timestamp_change(
        state: &mut WindowState,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
        focused: Option<FileItem>,
        window: HWND,
    ) {
        let support = active_fs
            .as_writable()
            .map(|w| w.timestamp_change_support())
            .unwrap_or(TimestampSupport::None);
        if matches!(support, TimestampSupport::None) {
            Self::toast_warn(state, crate::fl!("toast-timestamp-unsupported"));
            return;
        }
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // **ダイアログはここで開かず投函する**（#1940、属性変更と同じ理由）。
        post_modal(
            window,
            ModalDialogKind::TimestampChange {
                active_fs,
                items,
                focused,
            },
        );
    }

    /// 日時変更ダイアログを開く（[`ModalDialogKind::TimestampChange`] の配送先, #1940）。
    ///
    /// 能力判定と対象の確定は投函元（[`Self::apply_timestamp_change`]）が済ませているので、
    /// ここは「初期値を組む → 開く → 投入する」の 3 区間だけを持つ。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_timestamp_change(
        window: HWND,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
        focused: Option<FileItem>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        let support = active_fs
            .as_writable()
            .map(|w| w.timestamp_change_support())
            .unwrap_or(TimestampSupport::None);
        // 区間 1。
        let initial = Self::prefill_timestamps(&active_fs, focused.as_ref(), support);
        let Some(h_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };

        // 区間 2。
        let dialog = TimestampDialog::new(window);
        let result = dialog.show(initial, support, h_font);

        // 区間 3。
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Ok(Some(spec)) = result else {
            LayoutController::restore_focus(state);
            return;
        };
        Self::submit_timestamp_change(state, active_fs, items, spec, window);
    }

    /// ダイアログが確定した指定を、対象ごとの新日時へ展開してジョブへ投入する（#1465）。
    ///
    /// ダイアログを開く手前（能力判定・対象の決定）と切り離してあるのは、**モードによって
    /// 分かれるのは新日時の作り方だけ**で、旧日時の捕捉も履歴の登録も投入も共通だから。
    /// ここだけを直接呼べばモーダルを開かずに展開を測れる。
    fn submit_timestamp_change(
        state: &mut WindowState,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
        spec: TimestampChangeSpec,
        window: HWND,
    ) {
        if spec.is_no_change() {
            LayoutController::restore_focus(state);
            return;
        }
        let kinds = spec.kinds();

        // 旧日時は変更する種別のみ捕捉する。Undo に使うのはどちらのモードでも同じで、
        // 相対シフトではこれが**新日時の基準**そのものになる。
        let mut undo_items = Vec::with_capacity(items.len());
        let mut entries: Vec<(PathBuf, FileTimestamps)> = Vec::with_capacity(items.len());
        let mut names: Vec<String> = Vec::with_capacity(items.len());
        let mut skipped = 0usize;
        for item in &items {
            let old = Self::capture_old_timestamps(&active_fs, item, kinds);
            let new = match spec {
                TimestampChangeSpec::Absolute(ts) => ts,
                // 元の日時を求められない項目は**その項目ごと**対象から外す。種別ごとに落とすと、
                // チェックしたのに動かなかった日時が黙って残る（#1621 が嫌ったのと同じ形）。
                TimestampChangeSpec::Relative { shift, .. } => {
                    match Self::shifted_timestamps(&old, kinds, &shift) {
                        Some(new) => new,
                        None => {
                            skipped += 1;
                            continue;
                        }
                    }
                }
            };
            undo_items.push(TimestampChangeItem {
                path: item.path.clone(),
                name: item.name.clone(),
                old,
                new,
            });
            entries.push((item.path.clone(), new));
            names.push(item.name.clone());
        }

        if skipped > 0 {
            Self::toast_warn(
                state,
                crate::fl!("toast-timestamp-shift-skipped", count = skipped),
            );
        }
        if entries.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // 属性変更と同じく、実際に適用できた subset だけを履歴へ載せる（#939）。
        let record = OperationRecord::UpdateTimestamps {
            fs: active_fs.clone(),
            items: undo_items,
        };
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-update-timestamps")));
        FileOperationController::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardBulkChange(record)),
            |jm| jm.request_update_timestamps(entries, names, active_fs, Some(window.into())),
        );
        LayoutController::restore_focus(state);
    }

    /// 選択項目のブロックを解除する（`IDM_FILE_UNBLOCK`, #1373）——`Zone.Identifier`
    /// （Mark of the Web）ストリームの一括削除。Explorer のプロパティで 1 件ずつ行う
    /// 「許可する」の一括版。
    ///
    /// - 対象は [`Self::collect_targets`]（一覧のマーク集合、無ければカーソル行。`..` は除外）。
    /// - 能力判定は `WritableFileSystem::supports_zone_identifier_removal`（対応はローカル FS と
    ///   ローカル基底の検索結果だけ）。非対応はトースト。
    /// - **フォルダーが含まれるときだけ確認を出す**。フォルダーは配下を常に再帰するので、
    ///   選択した数より多くの項目に触れる——その旨を訊く。ファイルだけなら無確認で投入する
    ///   （害の無い操作で、Explorer の「許可する」も確認しない）。
    /// - Undo 対象外。ストリームを作り直す逆操作には意味が無い。
    ///
    /// **ダイアログはここで開かず投函する**（#1940）。`&mut WindowState` を握ったまま
    /// `MessageBoxW` へ入ると再入した `wnd_proc` の借用と重なる。対象は押した時点で確定させて
    /// 連れていく（開くのは [`Self::confirm_unblock`]）。
    pub fn handle_unblock(state: &mut WindowState, pane_index: usize, window: HWND) {
        let Some((fs, items)) = Self::collect_targets(state, pane_index) else {
            LayoutController::restore_focus(state);
            return;
        };
        let supported = fs
            .as_writable()
            .is_some_and(|w| w.supports_zone_identifier_removal());
        if !supported {
            Self::toast_warn(state, crate::fl!("toast-unblock-unsupported"));
            return;
        }
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let has_folder = items.iter().any(|item| item.file_type.is_dir());
        if has_folder {
            post_modal(window, ModalDialogKind::UnblockConfirm { fs, items });
        } else {
            Self::start_unblock(state, fs, items);
        }
    }

    /// ブロックの解除を確認し、承認されたらジョブを投入する
    /// （[`ModalDialogKind::UnblockConfirm`] の配送先, #1373）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番（能力判定・対象の確定）は
    /// [`Self::handle_unblock`] で済んでいる。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn confirm_unblock(
        window: HWND,
        fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. 開く前 ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let title = crate::fl!("confirm-unblock-title");
        let message = crate::fl!("confirm-unblock-message", count = items.len());
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            LayoutController::restore_focus(state);
            return;
        }
        Self::start_unblock(state, fs, items);
    }

    /// 承認済み（または確認不要）のブロック解除を投入する（#1373）。
    ///
    /// 実際に消した件数はジョブと共有するカウンターに溜まり、完了通知で
    /// `pending_unblock` から引いてトーストに出す（`FileOperationController` の完了処理）。
    /// Undo 文脈は登録しない（不可逆）。
    fn start_unblock(state: &mut WindowState, fs: Arc<dyn FileSystem>, items: Vec<FileItem>) {
        let target = if items.len() == 1 {
            items[0].name.clone()
        } else {
            crate::fl!("dialog-attr-target-multiple", count = items.len())
        };
        let roots: Vec<PathBuf> = items.into_iter().map(|item| item.path).collect();
        let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let removed_for_job = removed.clone();
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-unblock")).with_target(target));
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_unblock_items(roots, fs, removed_for_job)
        });
        if let Some(id) = job_id {
            state.ui.pending_unblock.insert(id, removed);
        }
        LayoutController::restore_focus(state);
    }

    /// 対象ペインの現在 FS と選択項目（フォーカス行フォールバック込み）をまとめて取り出す。
    ///
    /// 親ディレクトリ擬似エントリ（`..`）は対象から除外する。`..` の `FileItem` は path が親
    /// ディレクトリ自身を指すため、フォーカスフォールバックで拾うとカレントの親フォルダーの属性/
    /// 日時を変えてしまう（batch_rename と同じ入口ガード, #939）。
    ///
    /// 範囲外の `pane_index` は `None`（`NavigationController::get_focused_item` と同じ規則,
    /// #2181）。添字で引くと panic するが、呼び出し元は「対象なし」として畳めばよい。
    fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(Arc<dyn FileSystem>, Vec<FileItem>)> {
        use crate::domain::file_system::FileType;
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let items = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .collect();
        Some((pane.get_current_fs(), items))
    }

    /// ダイアログの初期値。更新日時はフォーカス項目の `last_modified`、作成/アクセス日時は
    /// 3 種対応 FS（ローカル）のときだけ実ファイルから読み取る。
    fn prefill_timestamps(
        fs: &Arc<dyn FileSystem>,
        focused: Option<&FileItem>,
        support: TimestampSupport,
    ) -> FileTimestamps {
        let mut ft = FileTimestamps::default();
        let Some(item) = focused else {
            return ft;
        };
        ft.modified = item.last_modified;
        if matches!(support, TimestampSupport::All)
            && let Some(w) = fs.as_writable()
            && let Ok(read) = w.read_timestamps(&item.path)
        {
            ft.created = read.created;
            ft.accessed = read.accessed;
            if read.modified.is_some() {
                ft.modified = read.modified;
            }
        }
        ft
    }

    /// Undo 用の旧日時を、変更する種別だけ捕捉する。ローカルは実ファイルから 3 種読み取り、
    /// 読めない種別（GD の更新日時など）はフォーカス項目相当の `last_modified` にフォールバックする。
    fn capture_old_timestamps(
        fs: &Arc<dyn FileSystem>,
        item: &FileItem,
        kinds: TimestampKinds,
    ) -> FileTimestamps {
        let read = fs
            .as_writable()
            .and_then(|w| w.read_timestamps(&item.path).ok());
        let mut old = FileTimestamps::default();
        if kinds.created {
            old.created = read.and_then(|r| r.created);
        }
        if kinds.modified {
            old.modified = read.and_then(|r| r.modified).or(item.last_modified);
        }
        if kinds.accessed {
            old.accessed = read.and_then(|r| r.accessed);
        }
        old
    }

    /// 旧日時をシフトして新日時を作る（#1465）。変更する種別のうち **1 つでも**基準を取れない、
    /// あるいはシフト結果が表現できる範囲を外れるなら `None`＝この項目は対象から外す。
    ///
    /// 全か無かにするのは、種別ごとに落とすと「作成日時だけずれて更新日時は元のまま」という
    /// 中途半端な結果が黙って残るため。件数は呼び出し側がトーストで知らせる。
    fn shifted_timestamps(
        old: &FileTimestamps,
        kinds: TimestampKinds,
        shift: &TimestampShift,
    ) -> Option<FileTimestamps> {
        let mut new = FileTimestamps::default();
        for (wanted, base, slot) in [
            (kinds.created, old.created, &mut new.created),
            (kinds.modified, old.modified, &mut new.modified),
            (kinds.accessed, old.accessed, &mut new.accessed),
        ] {
            if !wanted {
                continue;
            }
            *slot = Some(shift.apply(base?)?);
        }
        Some(new)
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }

    /// 失敗を severity どおりの経路（トースト / モーダル）で知らせる。`toast_manager` が
    /// 未設定でもダイアログへフォールバックするので通知は落ちない。
    fn notify_error(window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::FileItemModel;
    use crate::domain::file_system::FileType;
    use crate::presentation::components::specs::{ListViewOperation, TreeViewOperation};
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, create_test_state_observing_dialogs, create_test_state_with_fs,
    };
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    use crate::tests::mocks::service_mock::MockDialogService;
    use crate::tests::mocks::ui_mock::{MockListView, MockTreeView};
    // 通知も `AppMessage` の投函になった（#1957）ので、入口は配送まで回して観測する。
    use crate::tests::modal_pump::with_modal_pump;

    fn null_window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn file_item(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// 「アクティブペインの FS」と「`services.file_system`（本番ではローカル固定）」が
    /// **別物**の状態を作る。戻り値は `(state, ローカル FS, ダイアログ)`。
    ///
    /// `create_test_state_with_fs` は両方に同じモックを据えるため、そのままでは #1123
    /// （どのペインでも常にローカル FS を引く）がテストを素通りしてしまう。ペイン側と
    /// ローカル側を分けて初めて「どちらの FS が呼ばれたか」で判定できる。
    fn state_with_distinct_local_fs(
        pane_fs: Arc<MockFileSystem>,
    ) -> (WindowState, Arc<MockFileSystem>, Arc<MockDialogService>) {
        let (mut state, dialogs) = create_test_state_observing_dialogs(pane_fs);
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.file_system = local_fs.clone();
        (state, local_fs, dialogs)
    }

    fn shown_properties(fs: &MockFileSystem) -> Vec<PathBuf> {
        fs.get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::ShowProperties(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    /// ツリーに 1 ノードだけ据えて選択する（node→`VirtualPath` の登録込み）。
    fn select_single_tree_node(state: &mut WindowState, vpath: VirtualPath, item: FileItem) {
        let view = Box::new(MockTreeView::new(vec![item]));
        let node = view.root_nodes()[0];
        view.select_node(node);
        state.ui.tree_view_state.item_map.insert(node, vpath);
        state.ui.tree_view_state.view = Some(view);
    }

    /// 指定した 1 件だけを載せたリストビューを差し込み、その行にカーソルを置く。
    fn focus_single_item(state: &mut WindowState, item: FileItem) {
        let mock_lv = Box::new(MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(vec![item])));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
    }

    fn parent_dir_entry() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// #1113: 親ディレクトリ（`..`）にカーソルがあるときはプロパティを開かない。
    ///
    /// `..` の `FileItem` は path が親フォルダー自身なので、通すと「`..` のプロパティ」ではなく
    /// **カレントの親フォルダーのプロパティ**が開く。他の操作（インラインリネーム・一括リネーム・
    /// 属性/日時の `collect_targets`・削除・複製 #1103）と同じく入口で落ちること。
    #[test]
    fn properties_ignores_parent_dir_entry() {
        let fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(fs.clone());
        focus_single_item(&mut state, parent_dir_entry());

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::ShowProperties(_))),
            "`..` に対してプロパティシートを開いてはならない: {:?}",
            fs.get_calls()
        );
    }

    /// `..` ガードが通常項目まで巻き込んでいないこと（過剰ガードの回帰止め）。
    #[test]
    fn properties_opens_for_normal_item() {
        let fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(fs.clone());
        let path = PathBuf::from("C:\\a.txt");
        focus_single_item(
            &mut state,
            FileItem::new(
                "a.txt".to_string(),
                path.clone(),
                FileType::File,
                0,
                None,
                0,
            ),
        );

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert!(
            fs.get_calls().contains(&CallLog::ShowProperties(path)),
            "通常項目のプロパティは開くべき: {:?}",
            fs.get_calls()
        );
    }

    /// #1123: 一覧の `I` は**アクティブペインの FS** でプロパティシートを開く。
    ///
    /// 従来は `services.file_system`（`main.rs` で `LocalFileSystem` 固定）から
    /// `as_shell_actionable()` を引いていたため、クラウド上の項目でもローカルの
    /// `ShellExecuteW` に URL / ID のパスが渡っていた。
    #[test]
    fn properties_uses_active_pane_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        let path = PathBuf::from("C:\\a.txt");
        focus_single_item(&mut state, file_item("a.txt", "C:\\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert_eq!(
            shown_properties(&pane_fs),
            vec![path],
            "ペインの FS でプロパティを開くべき"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "ローカル FS を引いてはならない: {:?}",
            local_fs.get_calls()
        );
    }

    /// #1123: シェル能力を持たない FS（クラウド / 接続型 / アーカイブ内）では、ローカル FS へ
    /// フォールバックせずに何も開かない。無反応の解消は toast 側の役目（`toast_manager` は
    /// ウィンドウを要するためテストでは未設定）。
    #[test]
    fn properties_on_shell_incapable_fs_does_not_fall_back_to_local() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, file_item("a.txt", "gdrive-file-id"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert!(
            shown_properties(&pane_fs).is_empty() && shown_properties(&local_fs).is_empty(),
            "シェル能力の無い FS ではどの FS でもプロパティを開いてはならない: pane={:?} local={:?}",
            pane_fs.get_calls(),
            local_fs.get_calls()
        );
    }

    /// #1123: プロパティシートの起動に失敗したら握り潰さず通知する。
    ///
    /// `toast_manager` 未設定の状態では `ErrorPresenter` がダイアログへフォールバックするので、
    /// `MockDialogService` の記録で「通知が出たか」を観測できる。
    #[test]
    fn properties_failure_is_reported() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        pane_fs.set_error(
            PathBuf::from("C:\\a.txt"),
            "ShellExecuteExW failed".to_string(),
        );
        let (mut state, _local_fs, dialogs) = state_with_distinct_local_fs(pane_fs);
        focus_single_item(&mut state, file_item("a.txt", "C:\\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "プロパティシートの起動失敗は通知されるべき"
        );
    }

    /// #1123: ツリーの `I` は**選択ノードの `VirtualPath` から解決した FS** で開く。
    ///
    /// テスト状態ではルーターのローカル FS がペイン FS なので、物理パスのノードはペイン FS へ
    /// 解決される。`services.file_system` が引かれていればこの assert が落ちる。
    #[test]
    fn tree_properties_uses_resolved_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        select_single_tree_node(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\dir")),
            file_item("dir", "C:\\dir"),
        );

        FilePropertiesController::handle_show_tree_properties(&mut state, null_window());

        assert_eq!(
            shown_properties(&pane_fs),
            vec![PathBuf::from("C:\\dir")],
            "ツリーノードの FS でプロパティを開くべき"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "ローカル FS を引いてはならない: {:?}",
            local_fs.get_calls()
        );
    }

    /// 選択中ノードを `path` 1 件だけのツリーへ据える（`VirtualPath::from_string` で解決）。
    fn select_tree_node_at(state: &mut WindowState, path: &str, name: &str) {
        select_single_tree_node(state, VirtualPath::from_string(path), file_item(name, path));
    }

    /// 疑似ノードを弾いたときのトースト文言だけが入口ごとに違うので、テストからも入口の別を
    /// 表せるようにしておく（#1620）。
    fn timestamp_target(
        state: &mut WindowState,
        window: HWND,
    ) -> Option<(Arc<dyn FileSystem>, PathBuf)> {
        FilePropertiesController::tree_target(
            state,
            window,
            crate::fl!("toast-timestamp-unsupported"),
        )
    }

    /// #1527 / #1620: ツリーの `T` / `A` は**ノードの `VirtualPath` から解決した FS** を対象にする。
    ///
    /// ペインのカレント FS を別インスタンスへ差し替えても、ローカルノードの解決結果はルーターの
    /// ローカル provider が持つ FS のままなので、両者はポインタで区別できる（#1545 と同じ型）。
    /// ペイン側を引くと、ツリーが指すパスを別 FS へ投げることになる。
    #[test]
    fn tree_target_resolves_fs_from_the_node() {
        let mut state = create_test_state();
        let pane_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(pane_fs.clone());
        select_tree_node_at(&mut state, "C:\\dir\\sub", "sub");

        let (fs, path) =
            timestamp_target(&mut state, null_window()).expect("ローカルノードは対象になること");

        assert!(
            !Arc::ptr_eq(&fs, &pane_fs),
            "ツリーの対象 FS はノード由来。ペインのカレントを使ってはならない（#1545）"
        );
        assert_eq!(
            path,
            PathBuf::from("C:\\dir\\sub"),
            "ローカルは境界形もロッシー形も同じ（従来経路の非回帰）"
        );
    }

    /// #1527 / #1545 / #1620: FS を解決できないノードでは対象を返さない＝ダイアログを開かない。
    ///
    /// 接続型やアーカイブは（接続情報・実体が無いテストでは）解決に失敗する。この経路が
    /// `None` を返さずパスだけで進むと、解決できていない FS 相当へ正規 URL や
    /// `書庫.zip\内部パス` を投げることになる（#870 / #963）。
    ///
    /// なお「境界形のパスを渡すこと」自体は、対象パスを FS 解決と**同じ `VirtualPath`** から
    /// `fs_boundary_path()` で導く構造で保証している（ロッシー形を取る経路をこの関数から無くした）。
    /// 境界形とロッシー形が食い違う FS はプロセス内で解決できないため、その分岐は実機検証で確かめる。
    #[test]
    fn tree_target_is_none_when_fs_cannot_be_resolved() {
        for path in [
            "sftp://user@host:22/upload/sub",
            "webdav://user@host:8080/dav/docs",
            "archive:///C:/a.zip!/inner/leaf",
        ] {
            let mut state = create_test_state();
            select_tree_node_at(&mut state, path, "sub");

            assert!(
                timestamp_target(&mut state, null_window()).is_none(),
                "FS を解決できない {path} で対象を返してはならない"
            );
        }
    }

    /// #1527: セクション見出しとクラウド疑似ルートは実体を持たないので対象にしない。
    ///
    /// 弾かないと `pinned://` のような文字列がローカル FS へ解決され、見出しを選んだだけで
    /// タイムスタンプ変更ダイアログが開く。
    #[test]
    fn tree_target_rejects_pseudo_root_nodes() {
        for path in [
            "drives://",
            "cloud://",
            "pinned://",
            "onedrive-root://",
            "sharepoint-root://",
        ] {
            let mut state = create_test_state();
            select_tree_node_at(&mut state, path, "見出し");

            assert!(
                timestamp_target(&mut state, null_window()).is_none(),
                "疑似ノード {path} を対象にしてはならない"
            );
        }
    }

    /// #1527: ツリー未選択（ツリー自体が無い場合も含む）は対象なし。
    #[test]
    fn tree_target_without_selection_is_none() {
        let mut state = create_test_state();

        assert!(
            timestamp_target(&mut state, null_window()).is_none(),
            "選択ノードが無ければ対象は決まらない"
        );
    }

    /// #1527: タイムスタンプ変更に対応しない FS のノードでは、ダイアログもジョブも出さずに
    /// 能力判定で止まる（`MockFileSystem` の `timestamp_change_support` は既定の `None`）。
    ///
    /// ツリーの `T` がリスト版と同じ能力判定を通ること＝入口ごとに条件が割れないことの確認。
    #[test]
    fn tree_timestamp_on_unsupported_fs_submits_no_job() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let mut state = create_test_state_with_fs(fs.clone());
        select_tree_node_at(&mut state, "C:\\dir", "dir");

        FilePropertiesController::handle_update_tree_timestamp(&mut state, null_window());

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::UpdateTimestamps(_))),
            "非対応 FS でタイムスタンプを書き換えてはならない: {:?}",
            fs.get_calls()
        );
    }

    /// #1527: 「更新日時だけ対応」の FS（Google Drive 相当）では、旧更新日時を取れないまま
    /// 操作を始めない。
    ///
    /// この FS は `read_timestamps` を持たないので `get_item` が旧値の唯一の供給元になる。
    /// 取れないまま進むと旧日時の無い `UpdateTimestamps` が積まれる——#1621 以降それは非可逆と
    /// 判定されるので黙った no-op にはならないが、**ツリーの対象は 1 件なので「変更はできたが
    /// 取り消せない操作」にしかならない**。取得失敗・値なしのどちらも `Err` で止める。
    #[test]
    fn tree_old_modified_refuses_to_start_without_the_previous_value() {
        let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let path = Path::new("gdrive-file-id");

        // 取れる: 旧値をそのまま返す
        let ok: Arc<dyn FileSystem> = Arc::new(
            MockFileSystem::new(vec![])
                .timestamp_support(TimestampSupport::ModifiedOnly)
                .item_last_modified(stamp),
        );
        assert_eq!(
            FilePropertiesController::tree_old_modified(&ok, path).unwrap(),
            Some(stamp)
        );

        // 通信・認証エラー: 握り潰さずそのエラーを返す
        let failing = MockFileSystem::new(vec![])
            .timestamp_support(TimestampSupport::ModifiedOnly)
            .item_last_modified(stamp);
        failing.set_should_fail(true);
        let failing: Arc<dyn FileSystem> = Arc::new(failing);
        assert!(
            FilePropertiesController::tree_old_modified(&failing, path).is_err(),
            "get_item が失敗したら操作を始めてはならない"
        );

        // 値なし（更新日時を変えられると言いながら現在値を返さない FS）
        let no_value: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly));
        assert!(
            FilePropertiesController::tree_old_modified(&no_value, path).is_err(),
            "旧更新日時が無いまま進んではならない"
        );
    }

    /// #1527: 3 種対応（ローカル）と非対応の FS では `get_item` を呼ばない。
    ///
    /// 前者は `read_timestamps` が実値を読むので不要、後者は能力照会のトーストで止まるだけ。
    /// `should_fail` を立てた FS でも `Ok(None)` が返ることが「問い合わせていない」証拠になる
    /// （呼んでいれば `Err` になる）。クラウドなら無駄な通信、SMB なら UI スレッドのブロック。
    #[test]
    fn tree_old_modified_does_not_query_when_the_value_is_not_needed() {
        for support in [TimestampSupport::All, TimestampSupport::None] {
            let fs = MockFileSystem::new(vec![]).timestamp_support(support);
            fs.set_should_fail(true);
            let fs: Arc<dyn FileSystem> = Arc::new(fs);

            assert_eq!(
                FilePropertiesController::tree_old_modified(&fs, Path::new("C:\\dir")).unwrap(),
                None,
                "{support:?} では get_item を呼ばない"
            );
        }
    }

    /// #1620: 属性変更に対応しない FS のノードでは、ダイアログもジョブも出さずに能力判定で止まる
    /// （`MockFileSystem` の `supports_attribute_change` は既定の `false`）。
    ///
    /// ツリーの `A` がリスト版と同じ能力判定を通ること＝入口ごとに条件が割れないことの確認。
    #[test]
    fn tree_attributes_on_unsupported_fs_submits_no_job() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let mut state = create_test_state_with_fs(fs.clone());
        select_tree_node_at(&mut state, "C:\\dir", "dir");

        FilePropertiesController::handle_show_tree_attributes(&mut state, null_window());

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::SetAttributes(_, _))),
            "非対応 FS で属性を書き換えてはならない: {:?}",
            fs.get_calls()
        );
    }

    /// #1620 / #1545: ツリーの `A` は**ノード由来の FS** へ問い合わせる（ペインのカレントではない）。
    ///
    /// この入口が [`FilePropertiesController::tree_target`] を通っていることの観測点でもある
    /// （疑似ノードのガードはその共有分＝`tree_target_rejects_pseudo_root_nodes` で測る。テスト
    /// 状態では疑似ノードが `as_writable() == None` の FS へ解決されるため、入口からはガードの
    /// 有無を区別できない）。
    ///
    /// ノード由来の FS は属性非対応なので、正しく解決していれば合流点のトーストで止まり何も
    /// 問い合わせない。ペイン側を引くと、属性対応を宣言しつつ必ず失敗する FS へ旧属性を
    /// 問い合わせることになり、エラー通知が残る。
    #[test]
    fn tree_attributes_resolve_fs_from_the_node_not_the_pane() {
        let node_fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(node_fs);
        let pane_fs = MockFileSystem::new(vec![]).attribute_change();
        pane_fs.set_should_fail(true);
        let pane_fs: Arc<dyn FileSystem> = Arc::new(pane_fs);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(pane_fs);
        select_tree_node_at(&mut state, "C:\\dir", "dir");

        FilePropertiesController::handle_show_tree_attributes(&mut state, null_window());

        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "ツリーの対象 FS はノード由来。ペインのカレントを引いてはならない（#1545）"
        );
    }

    /// #1620: 実ドライブのルート（`C:\`）は属性変更の対象にしない。
    ///
    /// 疑似ルートのガードは通ってしまう（`C:\` は実在するローカルパス）ので、この入口が自分で
    /// 落とす。観測点は「FS へ何も問い合わせず、エラー通知も出さない」こと——属性変更に対応し、
    /// かつ問い合わせれば必ず失敗する FS を据える。ガードを外すと `get_item(r"C:\")` が走り、
    /// 本番でも `FindFirstFileW` がルートを検索できずエラーモーダルになる
    /// （`local_filesystem::tests::get_item_cannot_read_a_drive_root` で実測を固定）。
    #[test]
    fn tree_attributes_on_a_drive_root_queries_nothing() {
        let fs = MockFileSystem::new(vec!["C:\\"]).attribute_change();
        fs.set_should_fail(true);
        let fs = Arc::new(fs);
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs.clone());
        select_tree_node_at(&mut state, "C:\\", "C:");

        FilePropertiesController::handle_show_tree_attributes(&mut state, null_window());

        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "ドライブルートは FS へ問い合わせる手前で落とす（エラーではなく非対応トースト）"
        );
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::SetAttributes(_, _))),
            "ドライブルートの属性を書き換えてはならない: {:?}",
            fs.get_calls()
        );
    }

    /// #1620: ツリーの旧属性は FS の実測値。取れないときは操作を始めない。
    ///
    /// ツリーには `FileItem` が無いので `get_item` が唯一の供給元。ここを握り潰して 0 を積むと、
    /// `is_undoable` は属性側の旧値を見ない（#1621）ため `Z` が**全属性クリアを書き戻す**。
    /// 日時側のような黙った no-op ではなく能動的な破壊なので、取得失敗は通知して中止する。
    #[test]
    fn tree_old_attributes_refuses_to_start_without_the_previous_value() {
        const READONLY_HIDDEN: u32 = 0x1 | 0x2;
        let path = Path::new("C:\\dir");

        // 取れる: 実測値をそのまま返す（0 で埋めない）
        let ok: Arc<dyn FileSystem> = Arc::new(
            MockFileSystem::new(vec!["C:\\dir"])
                .attribute_change()
                .item_attributes(READONLY_HIDDEN),
        );
        assert_eq!(
            FilePropertiesController::tree_old_attributes(&ok, path).unwrap(),
            Some(READONLY_HIDDEN)
        );

        // 取得エラー: 握り潰さずそのエラーを返す
        let failing = MockFileSystem::new(vec!["C:\\dir"])
            .attribute_change()
            .item_attributes(READONLY_HIDDEN);
        failing.set_should_fail(true);
        let failing: Arc<dyn FileSystem> = Arc::new(failing);
        assert!(
            FilePropertiesController::tree_old_attributes(&failing, path).is_err(),
            "get_item が失敗したら操作を始めてはならない"
        );
    }

    /// #1620: 属性変更に対応しない FS では `get_item` を呼ばない。
    ///
    /// 能力照会のトーストで止まるだけなので、旧属性は要らない。`should_fail` を立てた FS でも
    /// `Ok(None)` が返ることが「問い合わせていない」証拠になる（呼んでいれば `Err`）。
    /// クラウドなら無駄な通信、SMB なら UI スレッドのブロックになる。
    #[test]
    fn tree_old_attributes_does_not_query_when_the_value_is_not_needed() {
        let fs = MockFileSystem::new(vec!["C:\\dir"]);
        fs.set_should_fail(true);
        let fs: Arc<dyn FileSystem> = Arc::new(fs);

        assert_eq!(
            FilePropertiesController::tree_old_attributes(&fs, Path::new("C:\\dir")).unwrap(),
            None,
            "属性非対応の FS では get_item を呼ばない"
        );
    }

    /// #1621: 旧値を捕捉できない項目を含むレコードは可逆にならない。
    ///
    /// リスト入口は対象が複数あるので、ツリー（#1527）のように「始めない」ではなく**記録は残して
    /// 可逆性だけ落とす**（#541 の「統一履歴に全記録・可逆なものだけ Undo」）。ここで測るのは
    /// `capture_old_timestamps` が実際に作る値——`read_timestamps` を実装しない FS（GD 相当の
    /// `MockFileSystem`）では `item.last_modified` が唯一の供給元で、それが無ければ旧値は空になる。
    /// この状態を可逆と見なすと Undo が `update_timestamps(None, None, None)` ＝成功扱いの no-op になる。
    #[test]
    fn list_record_is_not_undoable_when_the_old_value_cannot_be_captured() {
        let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly));
        let spec = FileTimestamps {
            modified: Some(stamp + std::time::Duration::from_secs(60)),
            ..Default::default()
        };

        let mut without_old = file_item("a.txt", "gdrive://1");
        without_old.last_modified = None;
        let mut with_old = file_item("b.txt", "gdrive://2");
        with_old.last_modified = Some(stamp);

        let record = |item: &FileItem| {
            let old = FilePropertiesController::capture_old_timestamps(&fs, item, spec.kinds());
            OperationRecord::UpdateTimestamps {
                fs: fs.clone(),
                items: vec![TimestampChangeItem {
                    path: item.path.clone(),
                    name: item.name.clone(),
                    old,
                    new: spec,
                }],
            }
        };

        assert_eq!(
            FilePropertiesController::capture_old_timestamps(&fs, &without_old, spec.kinds())
                .modified,
            None,
            "旧値の供給元が無い（read_timestamps 非対応 かつ last_modified が空）"
        );
        assert!(
            !record(&without_old).is_undoable(),
            "旧値を捕捉できなかった項目の操作を「取り消せる」と見なしてはならない"
        );
        assert!(
            record(&with_old).is_undoable(),
            "last_modified から旧値を捕捉できていれば従来どおり可逆"
        );
    }

    /// #1123: IPC `ShowItemProperties` も引数のパスから解決した FS で開く。
    #[test]
    fn arg_properties_uses_resolved_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\a.txt"]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());

        FilePropertiesController::handle_show_arg_properties(
            &mut state,
            Path::new("C:\\a.txt"),
            null_window(),
        );

        assert_eq!(
            shown_properties(&pane_fs),
            vec![PathBuf::from("C:\\a.txt")],
            "引数パスから解決した FS でプロパティを開くべき"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "ローカル FS を引いてはならない: {:?}",
            local_fs.get_calls()
        );
    }

    // ─── 相対シフト（#1465） ──────────────────────────────────────────────

    /// ローカル時刻から `SystemTime` を作る。
    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> std::time::SystemTime {
        use chrono::TimeZone;
        chrono::Local
            .with_ymd_and_hms(y, mo, d, h, mi, s)
            .single()
            .expect("基準日時を作れない")
            .into()
    }

    /// `SystemTime` をローカルの年月日時分秒へ戻す（比較用）。
    fn parts(t: std::time::SystemTime) -> (i32, u32, u32, u32, u32, u32) {
        use chrono::{Datelike, Timelike};
        let dt: chrono::DateTime<chrono::Local> = t.into();
        (
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
        )
    }

    /// 更新日時を持つ項目（`ModifiedOnly` の FS では、これが旧日時の唯一の供給元）。
    fn item_modified_at(name: &str, path: &str, modified: std::time::SystemTime) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            Some(modified),
            0,
        )
    }

    /// 更新日時だけを変更する指定。
    fn modified_only() -> crate::domain::file_system::TimestampKinds {
        TimestampKinds {
            modified: true,
            ..Default::default()
        }
    }

    /// 相対シフトを投入できる状態（ジョブマネージャー付き）と FS を作る。
    fn state_for_shift() -> (WindowState, Arc<MockFileSystem>) {
        let fs = Arc::new(
            MockFileSystem::new(vec!["C:\\dir\\a.txt", "C:\\dir\\b.txt"])
                .timestamp_support(TimestampSupport::ModifiedOnly),
        );
        let mut state = create_test_state_with_fs(fs.clone());
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        (state, fs)
    }

    /// 投入した一括変更の内訳（Undo 用に控えた旧日時と新日時）を取り出す。
    fn submitted_timestamp_items(
        state: &WindowState,
    ) -> Vec<(PathBuf, FileTimestamps, FileTimestamps)> {
        state
            .ui
            .undo
            .pending
            .values()
            .find_map(|ctx| match ctx {
                JobHistoryContext::ForwardBulkChange(OperationRecord::UpdateTimestamps {
                    items,
                    ..
                }) => Some(
                    items
                        .iter()
                        .map(|i| (i.path.clone(), i.old, i.new))
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// #1465: 相対シフトの新日時は**項目ごとにその項目の旧日時から**求める。
    ///
    /// 絶対指定は全項目へ同じ値を配れるが、相対シフトで同じことをすると（例えばフォーカス行の
    /// 日時を全員に配ると）、選択した全ファイルの日時が 1 つに揃ってしまう——時計ズレ補正が
    /// 壊すのは、まさに残したいはずの撮影順序になる。
    #[test]
    fn a_relative_shift_starts_from_each_item_own_timestamp() {
        let (mut state, fs) = state_for_shift();
        let items = vec![
            item_modified_at("a.txt", "C:\\dir\\a.txt", at(2026, 8, 30, 10, 0, 0)),
            item_modified_at("b.txt", "C:\\dir\\b.txt", at(2020, 2, 29, 23, 30, 0)),
        ];

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            items,
            TimestampChangeSpec::Relative {
                kinds: modified_only(),
                shift: TimestampShift::parse("-0:0:1 0:0:0").expect("読める"),
            },
            null_window(),
        );

        let submitted = submitted_timestamp_items(&state);
        assert_eq!(submitted.len(), 2, "2 件とも投入されるべき");
        assert_eq!(
            submitted
                .iter()
                .map(|(path, _, new)| (path.clone(), parts(new.modified.expect("新日時が無い"))))
                .collect::<Vec<_>>(),
            vec![
                (PathBuf::from("C:\\dir\\a.txt"), (2026, 8, 29, 10, 0, 0)),
                (PathBuf::from("C:\\dir\\b.txt"), (2020, 2, 28, 23, 30, 0)),
            ],
            "各項目の旧日時から 1 日戻した値になっていない"
        );
        assert_eq!(
            submitted[0].1.modified.map(parts),
            Some((2026, 8, 30, 10, 0, 0)),
            "旧日時は控えたまま（Undo はこれを書き戻す）"
        );
    }

    /// #1465: 元の日時を求められない項目は**その項目ごと**外し、投入は残りだけで続ける。
    ///
    /// 種別ごとに落とすと「チェックしたのに動かなかった日時」が黙って残る（#1621 が嫌った
    /// 黙った no-op と同じ形）。一方で、ツリー（#1527）のように「1 件でも欠けたら始めない」には
    /// しない——リスト入口は対象が複数あるので、旧日時を取れた項目まで巻き込んで止めるのは
    /// 行き過ぎになる（#1621 の可逆性判定と同じ按分）。件数はトーストで知らせる。
    #[test]
    fn an_item_without_a_readable_timestamp_is_left_out_of_the_shift() {
        let (mut state, fs) = state_for_shift();
        let items = vec![
            item_modified_at("a.txt", "C:\\dir\\a.txt", at(2026, 8, 30, 10, 0, 0)),
            // `ModifiedOnly` の FS は `read_timestamps` を持たないので、`last_modified` の
            // 無い項目には旧日時の供給元が 1 つも無い。
            file_item("b.txt", "C:\\dir\\b.txt"),
        ];

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            items,
            TimestampChangeSpec::Relative {
                kinds: modified_only(),
                shift: TimestampShift::parse("-0:0:1 0:0:0").expect("読める"),
            },
            null_window(),
        );

        let submitted = submitted_timestamp_items(&state);
        assert_eq!(
            submitted
                .iter()
                .map(|(p, _, _)| p.clone())
                .collect::<Vec<_>>(),
            vec![PathBuf::from("C:\\dir\\a.txt")],
            "旧日時を取れない項目を投入してはならない"
        );
    }

    /// #1465: 1 件も基準を取れなければジョブを投入しない（履歴も残さない）。
    ///
    /// 空の `entries` を投げても `request_update_timestamps` は `None` を返すが、その手前で
    /// 止めておかないと「何も起きないのに操作が 1 つ進んだ」ように見える。
    #[test]
    fn a_shift_with_no_readable_item_submits_nothing() {
        let (mut state, fs) = state_for_shift();

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            vec![file_item("a.txt", "C:\\dir\\a.txt")],
            TimestampChangeSpec::Relative {
                kinds: modified_only(),
                shift: TimestampShift::parse("-0:0:1 0:0:0").expect("読める"),
            },
            null_window(),
        );

        assert_eq!(state.ui.processing_tasks_count, 0, "ジョブを投入している");
        assert!(
            submitted_timestamp_items(&state).is_empty(),
            "履歴へ載せてはならない"
        );
    }

    /// #1465: 量が 0 の相対シフトは、種別を 1 つもチェックしていない絶対指定と同じ扱い。
    #[test]
    fn a_zero_shift_submits_nothing() {
        let (mut state, fs) = state_for_shift();

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            vec![item_modified_at(
                "a.txt",
                "C:\\dir\\a.txt",
                at(2026, 8, 30, 10, 0, 0),
            )],
            TimestampChangeSpec::Relative {
                kinds: modified_only(),
                shift: TimestampShift::parse("0:0:0 0:0:0").expect("読める"),
            },
            null_window(),
        );

        assert_eq!(state.ui.processing_tasks_count, 0, "ジョブを投入している");
    }

    /// #1465: 絶対指定は従来どおり**全項目へ同じ新日時**を配る（非回帰）。
    #[test]
    fn an_absolute_specification_still_gives_every_item_the_same_value() {
        let (mut state, fs) = state_for_shift();
        let target = at(2000, 1, 1, 0, 0, 0);
        let items = vec![
            item_modified_at("a.txt", "C:\\dir\\a.txt", at(2026, 8, 30, 10, 0, 0)),
            item_modified_at("b.txt", "C:\\dir\\b.txt", at(2020, 2, 29, 23, 30, 0)),
        ];

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            items,
            TimestampChangeSpec::Absolute(FileTimestamps {
                modified: Some(target),
                ..Default::default()
            }),
            null_window(),
        );

        let submitted = submitted_timestamp_items(&state);
        assert_eq!(submitted.len(), 2);
        for (path, _, new) in &submitted {
            assert_eq!(
                new.modified,
                Some(target),
                "{} に別の値が配られた",
                path.display()
            );
        }
    }

    /// #1465: シフトの全か無か。変更する種別のうち 1 つでも基準が無ければ項目ごと外す。
    ///
    /// 種別ごとに落とすと「作成日時だけずれて更新日時は元のまま」という中途半端な結果が
    /// 黙って残る。表現できる範囲を外れる結果も同じ扱いで、書けても直せない日時を作らない。
    #[test]
    fn a_shift_is_all_or_nothing_within_one_item() {
        let both = TimestampKinds {
            created: true,
            modified: true,
            ..Default::default()
        };
        let one_day = TimestampShift::parse("0:0:1 0:0:0").expect("読める");
        let old_both = FileTimestamps {
            created: Some(at(2026, 8, 30, 9, 0, 0)),
            modified: Some(at(2026, 8, 30, 10, 0, 0)),
            ..Default::default()
        };

        let shifted = FilePropertiesController::shifted_timestamps(&old_both, both, &one_day)
            .expect("両方に基準があるので求まる");
        assert_eq!(
            (
                shifted.created.map(parts),
                shifted.modified.map(parts),
                shifted.accessed
            ),
            (
                Some((2026, 8, 31, 9, 0, 0)),
                Some((2026, 8, 31, 10, 0, 0)),
                None
            ),
            "チェックした種別だけをずらすべき"
        );

        let missing_created = FileTimestamps {
            created: None,
            ..old_both
        };
        assert!(
            FilePropertiesController::shifted_timestamps(&missing_created, both, &one_day)
                .is_none(),
            "作成日時の基準が無いのに更新日時だけずらしてはならない"
        );

        let out_of_range = TimestampShift::parse("9999:0:0 0:0:0").expect("読める");
        assert!(
            FilePropertiesController::shifted_timestamps(&old_both, both, &out_of_range).is_none(),
            "表現できる範囲を外れる結果を投入してはならない"
        );
    }

    // ===== ブロックの解除（#1373）=====

    /// 解除に対応する FS を据え、ジョブ投入まで見られる状態を作る。戻り値は
    /// `(state, ペイン FS, ダイアログ)`。
    fn state_for_unblock(
        paths: Vec<&str>,
    ) -> (WindowState, Arc<MockFileSystem>, Arc<MockDialogService>) {
        let fs = Arc::new(MockFileSystem::new(paths).zone_identifier_removal());
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs.clone());
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        (state, fs, dialogs)
    }

    fn dir_item(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// 非対応 FS（`supports_zone_identifier_removal() == false`）ではジョブを起こさず、確認も
    /// 出さない。トーストで返るだけ（`toast_manager` 未設定のテストでは無音）。
    #[test]
    fn unblock_on_unsupported_fs_submits_no_job_and_asks_nothing() {
        let fs = Arc::new(MockFileSystem::new(vec![r"C:\dir\a.txt"]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert!(
            state.ui.pending_unblock.is_empty(),
            "非対応 FS でジョブを起こしてはならない"
        );
        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(dialogs.confirm_calls.lock().unwrap().is_empty());
    }

    /// ファイルだけの選択は**無確認で**投入する（Explorer の「許可する」も確認しない）。
    /// 投入の記帳（`pending_unblock` の控え・処理中カウント）が揃うこと。
    #[test]
    fn unblock_with_only_files_submits_without_confirm() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![r"C:\dir\a.txt"]);
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert!(
            dialogs.confirm_calls.lock().unwrap().is_empty(),
            "ファイルだけの選択で確認を出してはならない"
        );
        assert_eq!(
            state.ui.pending_unblock.len(),
            1,
            "件数カウンターが控えられていない"
        );
        assert_eq!(state.ui.processing_tasks_count, 1);
        assert!(
            state.ui.undo.pending.is_empty(),
            "不可逆な操作なので Undo 文脈を登録してはならない"
        );
    }

    /// フォルダーが含まれる選択は確認を挟み、「いいえ」なら何も投入しない。
    #[test]
    fn unblock_with_a_folder_asks_first_and_cancel_submits_nothing() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![r"C:\dir\sub"]);
        focus_single_item(&mut state, dir_item("sub", r"C:\dir\sub"));
        dialogs.push_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert_eq!(
            dialogs.confirm_calls.lock().unwrap().len(),
            1,
            "フォルダーを含む選択では確認を 1 回出すこと"
        );
        assert!(state.ui.pending_unblock.is_empty());
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    /// フォルダーが含まれる選択で「はい」なら、確認のあとに投入される。
    #[test]
    fn unblock_with_a_folder_submits_after_confirmation() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![r"C:\dir\sub"]);
        focus_single_item(&mut state, dir_item("sub", r"C:\dir\sub"));
        dialogs.push_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert_eq!(dialogs.confirm_calls.lock().unwrap().len(), 1);
        assert_eq!(state.ui.pending_unblock.len(), 1);
        assert_eq!(state.ui.processing_tasks_count, 1);
    }

    /// `..` にカーソルがあるときは対象にしない（`collect_targets` の入口ガード、#1113 と同型）。
    /// 通すと**カレントの親フォルダー**の配下を丸ごと再帰することになる。
    #[test]
    fn unblock_ignores_parent_dir_entry() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![]);
        focus_single_item(&mut state, parent_dir_entry());

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert!(dialogs.confirm_calls.lock().unwrap().is_empty());
        assert!(state.ui.pending_unblock.is_empty());
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    // ---- collect_targets（#2181）----

    /// 範囲外の `pane_index` は `None`（添字で引いていた頃は index out of bounds で panic）。
    #[test]
    fn collect_targets_is_none_for_an_out_of_range_pane() {
        let fs = Arc::new(MockFileSystem::new(vec![r"C:\dir\a.txt"]));
        let mut state = create_test_state_with_fs(fs);
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);

        assert!(FilePropertiesController::collect_targets(&state, 1).is_none());
    }

    /// `Some` 側は従来どおり——そのペインの現在 FS と選択項目（フォーカス行フォールバック）。
    ///
    /// ペインの FS と `services.file_system` を別物にしておく（`state_with_distinct_local_fs`）。
    /// 同じ `Arc` だと、ローカル固定を返す退行（#1123 の形）でも通ってしまう。
    #[test]
    fn collect_targets_keeps_the_pane_fs_and_targets() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![r"C:\dir\a.txt"]));
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));

        let (got_fs, items) =
            FilePropertiesController::collect_targets(&state, 0).expect("範囲内のペインは Some");

        assert!(
            std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&pane_fs)),
            "ペインの現在 FS を返すこと"
        );
        assert!(
            !std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&local_fs)),
            "services.file_system（ローカル固定）を返してはならない"
        );
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["a.txt"]
        );
    }

    /// 呼び出し元は `None` を「対象なし」へ畳む——確認もジョブも起こさない。
    /// 添字で引いていた頃は入口ごと panic していた。
    #[test]
    fn unblock_with_an_out_of_range_pane_does_nothing() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![r"C:\dir\a.txt"]);
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 1, w)
        });

        assert!(dialogs.confirm_calls.lock().unwrap().is_empty());
        assert!(state.ui.pending_unblock.is_empty());
        assert_eq!(state.ui.processing_tasks_count, 0);
    }
}
