//! プレビューペインの制御（#795 Phase B）。
//!
//! 選択ファイル → 非同期プレビュー生成（[`crate::application::preview`]）→ ホスト描画
//! （[`crate::presentation::components::preview_host::PreviewHost`]）を仲介する。選択が変わるたびに
//! 世代を進めて旧ジョブをキャンセルし、遅延到着した結果を破棄する（サムネイルの
//! `ViewportRolesUpdater` と同じ陳腐化戦略を単一ターゲット向けに簡約したもの）。
//!
//! 表示面は右ドッキングペイン。幅/ON-OFF は `WindowConfig` へ永続化し（#796）、単一ファイル選択時は
//! 内容プレビューの下に詳細情報（名前/種類/サイズ/更新日時/属性）を併記する。複数選択・非選択は
//! ダイジェスト/フォルダー情報を表示する。
//!
//! ## 表示面は右ペインだけ（#1531）
//!
//! かつては Quick Look ポップアップ（#40）という第 2 の器があり、開いている間はそちらへ描いて右ペインを
//! 休止させていた（[`PreviewContent`] は画像の DIB ハンドルや IPreviewHandler の一時ディレクトリ
//! guard を所有していて複製できず、2 面へ同時に配れないため）。**器が 2 つあっても内容の生成元は
//! ここ 1 つだけで、差は器だけだった**ので、#1531 で右ペインへ一本化した。描画先の切り替え・休止の
//! 断り・復帰処理はまとめて無くなり、生成した内容の宛先は
//! `ui_components.preview_host` 一択になっている。

use crate::application::preview::{
    self, DecodeOptions, MetaReason, PreviewRequest, PreviewResult, PreviewText, TextEncoding,
};
use crate::domain::FileType;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::preview_host::{
    PreviewColors, PreviewContent, PreviewDetails, PreviewHost,
};
use crate::presentation::utils::format_size;
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::layout_state::{PreviewShown, PreviewTextSource};
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};
use windows::Win32::Foundation::HWND;

pub struct PreviewController;

impl PreviewController {
    /// プレビューペインの表示/非表示をトグルする（`IDM_VIEW_PREVIEW`）。
    ///
    /// ON にすると（未生成なら）ホストを生成し、レイアウトし直して現在の選択で初回生成を投入する。
    /// OFF にすると in-flight ジョブをキャンセルし、レイアウトでホストを隠す。
    pub fn toggle(state: &mut WindowState, window: HWND) {
        let now_on = !state.ui.layout_state.preview_visible;
        state.ui.layout_state.preview_visible = now_on;

        if now_on {
            Self::ensure_host(state, window);
        } else {
            Self::cancel_in_flight(state);
            // 生成中に閉じるとジョブは捨てられ、ホストには「読み込み中」が残ったままになる。
            // 閉じているあいだ「何を出しているか」は主張できないので同一性も落とす（#1569）。
            // 残すと、開き直したときに同じ対象として弾かれて投入し直されず、選択が動くまで
            // 「読み込み中」のまま固まる。
            state.ui.layout_state.preview_shown = None;
        }
        Self::relayout(state, window);
        if now_on {
            Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
        }
    }

    /// 選択・一覧が変わったときに呼ぶ。プレビュー表示中なら選択状態に応じて表示を切り替える（#796）:
    /// - 2 件以上選択 → 「N 個選択・合計サイズ」ダイジェスト。
    /// - 単一ファイル → 内容プレビュー（非同期）＋詳細情報（同期）。
    /// - フォルダー/対象なし → フォルダー情報（アイコン＋名前＋項目数）。
    ///
    /// ## 呼び出し元は 2 系統ある（#1569）
    ///
    /// 1. **選択の移動**: `ILVN_COMMAND_TARGET_CHANGED` / `ILVN_GOT_FOCUS`。
    /// 2. **一覧の差し替え**: フォルダー移動の確定点（`DirectoryListingController`）。
    ///
    /// 2 が要るのは、1 の通知が `CommandTargetSummary` の**差分**でしか飛ばず、その要約が
    /// 表示 index しか持たない＝**どの一覧を見ているかを持たない**ため。`IDM_NAV_UP` のように
    /// 移動前後でカーソル index が一致すると要約が変わらず、通知が 1 度も飛ばないまま
    /// **移動前のファイルのプレビューが残る**（#1569。実機で 2/2 回再現）。
    ///
    /// 入口が 2 つになるので、**出すものが変わったときだけ描き直す**
    /// （[`PreviewShown`] の比較）。同じ対象への再列挙（F5 / ファイル監視）でジョブを投げ直さない
    /// ため、「読み込み中」が挟まらず、文字コードの手動指定（#1361）も生き残る。
    pub fn update_for_selection(state: &mut WindowState, pane_index: usize) {
        if !Self::is_active(state) {
            return;
        }
        if pane_index >= state.ui.pane_manager.panes.len() {
            return;
        }

        // 選択（is_selected）とフォーカスのスナップショットを収集する。借用はこのブロックで閉じ、
        // 以後の分岐が state を可変借用できるようにする。ParentDir（`..`）は常に除外する。
        let mut selected: Vec<FileItem> = Vec::new();
        let mut focused: Option<FileItem> = None;
        {
            let tab = state.ui.pane_manager.panes[pane_index].active_tab();
            if let Some(lv) = tab.list_view.as_ref() {
                // ハイライト選択（チェック集合ではない）を対象にする。選択数ぶんだけ走査するので
                // 大規模フォルダーでも軽い。`..` は常に除外する。
                for idx in lv.get_selected_item_indices() {
                    if idx >= 0
                        && let Some(it) = lv.item_at(idx as usize)
                        && it.file_type != FileType::ParentDir
                    {
                        selected.push(it);
                    }
                }
                focused = lv
                    .get_focused_item_index()
                    .and_then(|index| lv.item_at(index as usize))
                    .filter(|it| it.file_type != FileType::ParentDir);
            }
        }

        // いま出すべきものを 1 値に確定し、直前に出したものと同じなら何もしない（#1569）。
        let shown = Self::desired_content(state, pane_index, &selected, focused.as_ref());
        if state.ui.layout_state.preview_shown.as_ref() == Some(&shown) {
            return;
        }
        state.ui.layout_state.preview_shown = Some(shown);

        // 複数選択 → ダイジェスト。旧要求は無効化して遅延結果の混入を防ぐ。
        if selected.len() >= 2 {
            Self::invalidate(state);
            Self::show_multi_digest(state, &selected);
            return;
        }

        // 単一選択があればそれを、無ければフォーカス項目を対象にする。
        let target = selected.into_iter().next().or(focused);

        match target {
            // 単一ファイル: 内容＋詳細を表示する。
            Some(item) if !item.file_type.is_dir() => {
                Self::show_file(state, pane_index, item);
            }
            // フォルダー or 対象なし → フォルダー情報。旧要求を無効化してから差し替える
            // （直前ファイルのジョブ完了で古い内容に上書きされるのを防ぐ）。
            other => {
                Self::invalidate(state);
                Self::show_folder_info(state, pane_index, other);
            }
        }
    }

    /// この選択状態で出すべき内容の同一性（#1569）。分岐は `update_for_selection` の描画側と
    /// **同じ順序**でなぞる（複数選択 → 単一ファイル → フォルダー/対象なし）。
    fn desired_content(
        state: &WindowState,
        pane_index: usize,
        selected: &[FileItem],
        focused: Option<&FileItem>,
    ) -> PreviewShown {
        if selected.len() >= 2 {
            return PreviewShown::Multi {
                count: selected.len(),
                total_size: selected
                    .iter()
                    .filter(|it| !it.file_type.is_dir())
                    .map(|it| it.size)
                    .sum(),
            };
        }
        // どの一覧を見ているかも鍵に含める。項目の `path` だけでは、接続情報を持たない FS
        // （SFTP/FTP のリモート絶対パス）で別ホストの同名同サイズのファイルと衝突する。
        let pane = &state.ui.pane_manager.panes[pane_index];
        let folder_url = pane.get_current_path().to_canonical_url();
        match selected.first().or(focused) {
            Some(item) if !item.file_type.is_dir() => PreviewShown::File {
                folder_url,
                path: item.path.clone(),
                name: item.name.clone(),
                size: item.size,
                modified: item.last_modified,
                attributes: item.attributes,
            },
            Some(dir) => PreviewShown::Folder {
                folder_url,
                path: dir.path.clone(),
                name: dir.name.clone(),
                modified: dir.last_modified,
            },
            None => PreviewShown::CurrentFolder {
                url: folder_url,
                item_count: Self::current_folder_item_count(pane),
            },
        }
    }

    /// 現在フォルダーの項目数（`..` を除く）。`..` があれば必ず先頭なので、総数から先頭分だけ
    /// 差し引く（O(1)）。表示（[`show_folder_info`](Self::show_folder_info)）と同一性
    /// （[`desired_content`](Self::desired_content)）で同じ値を使うための単一ソース。
    fn current_folder_item_count(pane: &crate::presentation::components::pane::Pane) -> usize {
        pane.active_tab()
            .list_view
            .as_ref()
            .map(|lv| {
                let n = lv.get_item_count().max(0) as usize;
                let has_parent = lv
                    .item_at(0)
                    .map(|it| it.file_type == FileType::ParentDir)
                    .unwrap_or(false);
                n.saturating_sub(has_parent as usize)
            })
            .unwrap_or(0)
    }

    /// 起動時の復元（#796）。config で ON だった場合、ホストを生成してレイアウトし直し、現在の
    /// 選択で初回内容を投入する（`toggle` の ON 分岐と同手順。可視フラグは復元済み）。
    pub fn restore_after_init(state: &mut WindowState, window: HWND) {
        if !state.ui.layout_state.preview_visible {
            return;
        }
        Self::ensure_host(state, window);
        Self::relayout(state, window);
        Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
    }

    /// 単一ファイル: 詳細情報を同期表示し、内容プレビューを非同期生成する（#795 の投入経路）。
    fn show_file(state: &mut WindowState, pane_index: usize, item: FileItem) {
        // 詳細情報は選択項目から即座に組み立てられる（UI ブロックなし）。内容とは独立に表示する。
        let details = Self::build_details(&item);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(Some(details));
        }

        let fs = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .navigator
            .get_current_fs();
        let is_virtual = Self::path_is_virtual(&item.path);

        let request = PreviewRequest {
            fs,
            path: item.path.clone(),
            display_name: item.name.clone(),
            file_type: item.file_type,
            size: item.size,
            is_virtual,
        };

        // 世代を進め、旧ジョブをキャンセルしてから新規投入する。文字コードの手動指定（#1361）は
        // 表示対象が変わった時点で解除する——指定は「いま化けているこのファイルを読み直す」ための
        // 救済であって、以後のすべてのファイルへ効かせる設定ではない。
        let target = Self::bump_generation(state);
        Self::cancel_in_flight(state);
        Self::forget_text_source(state);
        if let Some(jm) = state.services.job_manager.as_ref() {
            let job_id =
                jm.request_preview(target, request, state.services.preview_resolver.clone());
            state.ui.layout_state.preview_in_flight = Some(job_id);
        }
        // 生成中は「読み込み中」を出す（画像/テキストの体感遅延を埋める）。詳細は保持される。
        Self::show_message(state, crate::fl!("preview-loading"));
    }

    /// 複数選択のダイジェスト（件数＋合計サイズ）を中央表示する。詳細ストリップは消す。
    fn show_multi_digest(state: &mut WindowState, selected: &[FileItem]) {
        let count = selected.len();
        // 合計サイズはファイルのみ（フォルダーはサイズを持たない）。
        let total: u64 = selected
            .iter()
            .filter(|it| !it.file_type.is_dir())
            .map(|it| it.size)
            .sum();
        let msg = crate::fl!(
            "preview-multi",
            count = count.to_string(),
            size = format_size(total)
        );
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(None);
            host.set_content(PreviewContent::Message(msg));
        }
    }

    /// フォルダー情報（対象フォルダー or 現在フォルダー）をメタ表示する。詳細ストリップは消す。
    fn show_folder_info(state: &mut WindowState, pane_index: usize, folder: Option<FileItem>) {
        let pane = &state.ui.pane_manager.panes[pane_index];
        let (title, icon_path, lines) = if let Some(dir) = folder {
            // フォーカス中のサブフォルダー: 名前＋種類＋更新日時。
            let icon_path = (!Self::path_is_virtual(&dir.path)).then(|| dir.path.clone());
            let mut lines = vec![crate::fl!("file-type-dir")];
            if let Some(m) = dir.last_modified {
                let dt: chrono::DateTime<chrono::Local> = m.into();
                lines.push(dt.format("%Y/%m/%d %H:%M").to_string());
            }
            (dir.name, icon_path, lines)
        } else {
            // 対象なし → 現在フォルダー: 名前＋種類＋項目数（`..` を除く）。
            let current = pane.get_current_path().clone();
            let title = safe_title(
                current
                    .file_name()
                    .unwrap_or_else(|| current.to_string_lossy().to_string()),
            );
            let item_count = Self::current_folder_item_count(pane);
            let current_pb = std::path::PathBuf::from(current.to_string_lossy().to_string());
            let icon_path = (!Self::path_is_virtual(&current_pb)).then_some(current_pb);
            let lines = vec![
                crate::fl!("file-type-dir"),
                crate::fl!("preview-folder-items", count = item_count.to_string()),
            ];
            (title, icon_path, lines)
        };
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(None);
            host.set_content(PreviewContent::Meta {
                icon_path,
                title,
                lines,
            });
        }
    }

    /// 選択ファイルの詳細情報行（種類/サイズ/更新日時/属性）を i18n 済みで組み立てる（#796）。
    fn build_details(item: &FileItem) -> PreviewDetails {
        let rows = vec![
            (crate::fl!("preview-details-type"), Self::type_text(item)),
            (crate::fl!("preview-details-size"), format_size(item.size)),
            (
                crate::fl!("preview-details-modified"),
                Self::modified_text(item),
            ),
            (
                crate::fl!("preview-details-attributes"),
                Self::attributes_text(item.attributes),
            ),
        ];
        PreviewDetails {
            title: safe_title(item.name.clone()),
            rows,
        }
    }

    /// 種類ラベル（`file_item_roles` と同じ規則）。ディレクトリ/拡張子あり/拡張子なしを出し分ける。
    fn type_text(item: &FileItem) -> String {
        if item.file_type.is_dir() {
            crate::fl!("file-type-dir")
        } else if let Some(ext) = item.path.extension() {
            crate::fl!(
                "file-type-file",
                ext = ext.to_string_lossy().to_string().to_uppercase()
            )
        } else {
            crate::fl!("file-type-file-generic")
        }
    }

    /// 更新日時ラベル（`file_item_roles` と同じ書式 `%Y/%m/%d %H:%M`）。未取得は「不明」。
    fn modified_text(item: &FileItem) -> String {
        if let Some(m) = item.last_modified {
            let dt: chrono::DateTime<chrono::Local> = m.into();
            dt.format("%Y/%m/%d %H:%M").to_string()
        } else {
            crate::fl!("file-date-unknown")
        }
    }

    /// Win32 属性ビットを読み取り専用/隠し/システムのラベルへ展開する。該当なし（クラウド/
    /// アーカイブの `0` を含む）は「—」。
    fn attributes_text(attrs: u32) -> String {
        const READONLY: u32 = 0x1;
        const HIDDEN: u32 = 0x2;
        const SYSTEM: u32 = 0x4;
        let mut parts = Vec::new();
        if attrs & READONLY != 0 {
            parts.push(crate::fl!("preview-attr-readonly"));
        }
        if attrs & HIDDEN != 0 {
            parts.push(crate::fl!("preview-attr-hidden"));
        }
        if attrs & SYSTEM != 0 {
            parts.push(crate::fl!("preview-attr-system"));
        }
        if parts.is_empty() {
            crate::fl!("preview-attr-none")
        } else {
            parts.join(", ")
        }
    }

    /// パスが仮想（クラウド/アーカイブ等でシステムアイコンを引けない）かの判定
    /// （`pane_controller` と同じヒューリスティック）。
    fn path_is_virtual(path: &std::path::Path) -> bool {
        let s = path.to_string_lossy();
        s.starts_with("https://")
            || s.starts_with("gdrive://")
            || (path.is_relative() && !VirtualPath::is_shell_parsing_name(&s))
    }

    /// `WM_APP` PreviewReady 受信（#795）。世代が一致する結果のみ採用してホストへ描画する。
    pub fn handle_preview_ready(
        state: &mut WindowState,
        payload: crate::application::job_manager::PreviewReadyPayload,
    ) {
        // 世代不一致（選択が既に移動）なら破棄する。
        if payload.target != state.ui.layout_state.preview_generation {
            return;
        }
        if state.ui.layout_state.preview_in_flight == Some(payload.job_id) {
            state.ui.layout_state.preview_in_flight = None;
        }
        // テキストだけは別扱いにする。復号元のバイト列を憶えておき、文字コードの指定（#1361）で
        // 読み直さずに復号し直せるようにするため。
        if let PreviewResult::Text(text) = payload.result {
            state.ui.layout_state.preview_encoding_override = None;
            state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
                raw: text.raw.clone(),
                truncated: text.truncated,
                encoding: text.encoding,
                // 届いた時点の結論がそのまま「自動判別ならこうなる」の値になる。
                detected: text.encoding,
            });
            Self::show_text(state, text);
            return;
        }
        Self::forget_text_source(state);
        let content = Self::map_result(payload.result);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(content);
        }
    }

    // ─── 文字コードの手動指定（#1361）─────────────────────────────────────

    /// 「文字コードを指定して再表示」（`IDM_PREVIEW_ENCODING`）。候補のポップアップを出し、
    /// 選ばれた文字コードで**読み直さずに**復号し直す。
    ///
    /// テキストを表示していないときはトーストで返す。有効条件（`Command::enabled`）で塞がないのは
    /// #867 と同じ理由で、`CommandContext` にプレビューの内部状態を持ち込まないため。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと（ポップアップのモーダルループを
    /// 回すため `WindowState` を引数に取らない, #1725。コマンドディスパッチは `&mut WindowState`
    /// を握ったまま呼ぶので、`AppMessage::ShowPopupMenu` で投函してから来る）。
    pub unsafe fn open_encoding_menu(window: HWND) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::components::toast_notification::ToastOptions;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // 右ペインが非表示なら、復号元が残っていても指定のしようがない。ペインを
                    // 閉じても `preview_text_source` はそのままなので、ここを見ないと「メニューは
                    // 開くのに何も起きない」になる。
                    let source = Self::is_active(state)
                        .then(|| state.ui.layout_state.preview_text_source.clone())
                        .flatten();
                    let Some(source) = source else {
                        if let Some(toast) = &mut state.ui.toast_manager {
                            toast.show(ToastOptions::warning(crate::fl!(
                                "toast-preview-encoding-unavailable"
                            )));
                        }
                        return None;
                    };
                    let current = state.ui.layout_state.preview_encoding_override;
                    let anchor = Self::popup_anchor(state, window);
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme));
                    let builder = Self::build_encoding_menu(builder, &source, current);
                    Some(PopupRequest::new(builder, window, anchor))
                },
                |state, cmd, ()| {
                    if let Some(choice) =
                        menu::encoding_cmd_index(cmd).and_then(Self::encoding_for_index)
                    {
                        Self::apply_encoding(state, choice);
                    }
                    || {}
                },
            );
        }
    }

    /// ポップアップの並び順 index を指定へ写す（#1361）。
    ///
    /// 先頭は「自動判別へ戻す」なので `Some(None)`、以降が [`TextEncoding::MENU_CANDIDATES`] の並び。
    /// 範囲外（帯は取れたが候補が無い）は `None` で、何もしない。
    ///
    /// 純関数にしてあるのは、この対応こそが「選んだのと違う文字コードで読み直す」ずれの
    /// 発生源だから（帯 → index は `menu::encoding_cmd_index` が別に見張っている）。
    fn encoding_for_index(index: usize) -> Option<Option<TextEncoding>> {
        match index {
            0 => Some(None),
            n => TextEncoding::MENU_CANDIDATES.get(n - 1).copied().map(Some),
        }
    }

    /// 候補の項目を積む。表示位置は**描画先ホストの左上**にする（コマンドパレットやキーからも
    /// 開くので、マウスカーソル位置に出すと「別モニターのどこか」に開きうる, #867 と同じ判断。
    /// 右クリックで開いた場合もプレビューの角なので、目線からは遠くない）——そちらは
    /// [`popup_anchor`](Self::popup_anchor) が決める。
    ///
    /// `WindowState` を触らないので、ポップアップの「開く前」の区間から呼べる（#1725）。
    fn build_encoding_menu(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        source: &PreviewTextSource,
        current: Option<TextEncoding>,
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        // 先頭は「自動判別へ戻す」。判別結果を併記して、戻したときに何になるかを見せる。
        let mut builder = builder.add_check_item(
            menu::ENCODING_CMD_FIRST,
            &crate::fl!(
                "preview-encoding-auto",
                encoding = source.detected.label().to_string()
            ),
            current.is_none(),
            true,
        );
        builder = builder.add_separator();
        for (index, encoding) in TextEncoding::MENU_CANDIDATES.iter().enumerate() {
            builder = builder.add_check_item(
                menu::ENCODING_CMD_FIRST + 1 + index,
                encoding.label(),
                current == Some(*encoding),
                true,
            );
        }
        builder
    }

    /// ポップアップを出す画面座標（描画先ホストの左上から少し内側）。ホストがまだ無ければ
    /// ウィンドウの左上へ落とす。
    fn popup_anchor(state: &mut WindowState, window: HWND) -> (i32, i32) {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let offset = state.ui.theme_state.theme.scale(8);
        let target = state
            .ui
            .ui_components
            .preview_host
            .as_mut()
            .map(|host| host.hwnd())
            .filter(|hwnd| !hwnd.0.is_null())
            .unwrap_or(window);

        let mut rect = RECT::default();
        // SAFETY: 有効なウィンドウハンドルと、書き込み先の RECT を渡している。
        if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
            return (0, 0);
        }
        (rect.left + offset, rect.top + offset)
    }

    /// 保持している生バイト列を指定の文字コードで復号し直して描き直す（#1361）。
    ///
    /// `forced` が `None`（自動判別へ戻す）のときは、判別をやり直さず**届いた時点の結論**
    /// （[`PreviewTextSource::detected`]）を使う。判別に必要な ANSI コードページは OS に触れる
    /// infrastructure 層でしか引けないため、ここで判別を再現しようとすると既定値がずれる。
    fn apply_encoding(state: &mut WindowState, forced: Option<TextEncoding>) {
        let Some(source) = state.ui.layout_state.preview_text_source.clone() else {
            return;
        };
        let encoding = forced.unwrap_or(source.detected);
        let decoded = preview::decode_text_from(
            source.raw.clone(),
            source.truncated,
            DecodeOptions::forced(encoding),
        );
        state.ui.layout_state.preview_encoding_override = forced;
        state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
            encoding: decoded.encoding,
            ..source
        });
        Self::show_text(state, decoded);
    }

    /// 復号済みテキストをホストへ描き、詳細ストリップの「文字コード」行を更新する。
    fn show_text(state: &mut WindowState, text: PreviewText) {
        let encoding = text.encoding;
        let body = Self::text_body(text);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(PreviewContent::Text(body));
            host.upsert_detail_row(
                crate::fl!("preview-details-encoding"),
                encoding.label().to_string(),
            );
        }
    }

    /// テキストの復号元と手動指定を捨てる（#1361）。表示対象が変わった / テキスト以外を表示した
    /// ときに呼ぶ。これが `None` であること自体が「文字コードを指定できない状態」を意味する。
    fn forget_text_source(state: &mut WindowState) {
        state.ui.layout_state.preview_text_source = None;
        state.ui.layout_state.preview_encoding_override = None;
    }

    /// プレビュー内容の生成が要るか。右ペインが可視のときだけ（#1531 で一本化）。
    ///
    /// 外部からの呼び出し元は無いので私有（#1568）。表示の要否はこのモジュールの内側だけの
    /// 判断で、外はプレビューの有無を知らずに `update_for_selection` を呼べばよい。
    fn is_active(state: &WindowState) -> bool {
        state.ui.layout_state.preview_visible
    }

    // ─── 内部ヘルパ ───────────────────────────────────────────────────────

    /// プレビュー要求の世代を進めて新しいターゲットを返す。以後、旧世代の結果は
    /// `handle_preview_ready` の世代比較で破棄される。
    fn bump_generation(state: &mut WindowState) -> crate::application::preview::PreviewTarget {
        let g = &mut state.ui.layout_state.preview_generation;
        g.0 = g.0.wrapping_add(1);
        *g
    }

    /// 現在の要求を無効化する（世代を進め、in-flight ジョブをキャンセルする）。対象なしへの
    /// 遷移で、キュー済み・実行中の旧ジョブ結果が採用されないようにする。
    ///
    /// `pub` だったのは `QuickLookController` が閉じるときに呼んでいたためで、#1531 でその
    /// 呼び出し元ごと無くなったので私有へ戻した。
    fn invalidate(state: &mut WindowState) {
        Self::bump_generation(state);
        Self::cancel_in_flight(state);
        // 表示していたテキストはもう対象ではないので、文字コードの指定も一緒に捨てる（#1361）。
        Self::forget_text_source(state);
    }

    /// ホスト未生成なら生成する。配色は生成時点のテーマから導出して渡す（#1109）。以降のテーマ
    /// 変更は `LayoutController::apply_theme_all` が `PreviewHost::apply_theme` で配る。
    fn ensure_host(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.preview_host.is_none() {
            let colors = PreviewColors::from_tokens(
                state.ui.theme_state.theme.colors(),
                state.ui.theme_state.theme.is_dark(),
            );
            if let Ok(host) = PreviewHost::create(window, colors) {
                state.ui.ui_components.preview_host = Some(host);
            }
        }
    }

    /// in-flight プレビュージョブがあればキャンセルする。
    fn cancel_in_flight(state: &mut WindowState) {
        if let Some(old) = state.ui.layout_state.preview_in_flight.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(old);
        }
    }

    /// ホストへメッセージ（淡色中央）を表示する。
    fn show_message(state: &mut WindowState, message: String) {
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(PreviewContent::Message(message));
        }
    }

    /// クライアント全体でレイアウトし直す（ホストの配置/表示はレイアウトが担う）。
    fn relayout(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window_layout::MainWindowLayout;
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
            MainWindowLayout::layout(
                window,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }
    }

    /// 解決結果を描画内容へ変換する（i18n はここで済ませ、コンポーネントは i18n 非依存に保つ）。
    fn map_result(result: PreviewResult) -> PreviewContent {
        match result {
            PreviewResult::Image(bmp) => PreviewContent::Image(bmp),
            // 通常はここへ来ない（テキストは `handle_preview_ready` が復号元ごと憶えるため
            // 手前で分岐する）。到達しても同じ本文になるよう、整形は `text_body` に一本化する。
            PreviewResult::Text(t) => PreviewContent::Text(Self::text_body(t)),
            // OS の IPreviewHandler でホストする（PDF 等、#849）。実ホスティングは PreviewHost が
            // UI スレッドで行い、失敗時は同梱のフォールバック（メタ表示）へ落とす。
            PreviewResult::Handler(h) => PreviewContent::Handler {
                clsid: h.clsid,
                file_path: h.file_path,
                tempdir: h._tempdir,
                fallback: Box::new(Self::meta_content(h.fallback_meta)),
            },
            PreviewResult::Meta(m) => Self::meta_content(m),
        }
    }

    /// 表示する本文（末尾の「…（以下省略）」注記まで）。初回表示と文字コード指定後の再表示
    /// （#1361）で同じ整形を通す。
    fn text_body(text: PreviewText) -> String {
        let mut body = text.text;
        if text.truncated {
            body.push_str("\n\n");
            body.push_str(&crate::fl!("preview-truncated"));
        }
        body
    }

    /// メタ情報を描画内容（`PreviewContent::Meta`）へ変換する（i18n 済み）。フォールバック表示と
    /// 通常のメタ表示で共有する。
    fn meta_content(m: crate::application::preview::PreviewMeta) -> PreviewContent {
        let reason = match m.reason {
            MetaReason::Unsupported => crate::fl!("preview-meta-unsupported"),
            MetaReason::TooLarge => crate::fl!("preview-meta-too-large"),
            MetaReason::DecodeFailed => crate::fl!("preview-meta-failed"),
        };
        let lines = vec![reason, format_size(m.size)];
        // 実ファイル（非仮想）のみシステムアイコンを引ける。
        let icon_path = (!m.is_virtual).then(|| m.path.clone());
        PreviewContent::Meta {
            icon_path,
            title: safe_title(m.display_name),
            lines,
        }
    }
}

/// プレビューの**見出し**に出す名前を無害化する（#1987）。
///
/// 効かせるのは見出しだけで、[`PreviewContent::Text`] の本文には通さない。あちらはファイルの
/// 中身で、正当な右横書きの文書が双方向制御文字を持っている——本文まで開くと `<U+202B>` が
/// 散らばった読めない塊になる。`text_draw::draw_text` へ一律に仕込めない理由がここにある。
///
/// 呼ばれるのは選択が変わったときだけなので、確保の有無は測るまでもない。
fn safe_title(name: String) -> String {
    crate::domain::suspicious_name::display_safe(&name).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::DirectoryListingController;

    /// #1987: 詳細ストリップの見出し（ファイル名）で双方向制御文字を開く。
    ///
    /// 本文（[`PreviewContent::Text`]）には通さない。あちらはファイルの中身で、正当な
    /// 右横書きの文書が双方向制御文字を持っている——見出しと本文を同じ関数で塗ると、
    /// アラビア語やヘブライ語の文書が `<U+202B>` の散らばった塊になる。
    #[test]
    fn the_preview_heading_opens_bidi_controls() {
        let details = PreviewController::build_details(&crate::domain::file_system::FileItem::new(
            "photo\u{202E}gnp.exe".to_string(),
            std::path::PathBuf::from("photo\u{202E}gnp.exe"),
            crate::domain::file_system::FileType::File,
            1,
            None,
            0,
        ));
        assert_eq!(details.title, "photo<U+202E>gnp.exe");
    }
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item, push_second_pane,
    };

    /// ポップアップの並びと index → 指定の対応が一致していること（#1361）。
    ///
    /// ずれると「選んだのと違う文字コードで読み直す」形で現れ、しかも化けたまま表示されるので
    /// 気付きにくい。`show_encoding_menu` が項目を積む式（先頭に自動判別、以降
    /// [`TextEncoding::MENU_CANDIDATES`] の順）と同じ形でなぞる。
    #[test]
    fn encoding_index_matches_the_popup_order() {
        assert_eq!(PreviewController::encoding_for_index(0), Some(None));
        for (index, encoding) in TextEncoding::MENU_CANDIDATES.iter().enumerate() {
            assert_eq!(
                PreviewController::encoding_for_index(index + 1),
                Some(Some(*encoding)),
                "index {} は {} を指すこと",
                index + 1,
                encoding.label()
            );
        }
    }

    /// 候補の末尾より後ろの index は何も指さないこと。帯（16 枠）は候補より広いので、
    /// 帯の中でも候補の無い index が届きうる。
    #[test]
    fn index_beyond_the_candidates_selects_nothing() {
        assert_eq!(
            PreviewController::encoding_for_index(TextEncoding::MENU_CANDIDATES.len() + 1),
            None
        );
        assert_eq!(
            PreviewController::encoding_for_index(menu::ENCODING_CMD_CAPACITY - 1),
            None
        );
    }

    /// ポップアップに積む id が帯へ収まること（#1361）。溢れると末尾の候補の id が隣の帯へ
    /// はみ出し、`command_bands_are_mutually_disjoint` が守る境界の外で誤発火する。
    #[test]
    fn every_popup_item_stays_inside_the_band() {
        let last_id = menu::ENCODING_CMD_FIRST + TextEncoding::MENU_CANDIDATES.len();
        assert!(
            last_id <= menu::ENCODING_CMD_LAST,
            "候補 {} 件（＋自動判別）が帯（{:#x}..={:#x}）へ収まらない",
            TextEncoding::MENU_CANDIDATES.len(),
            menu::ENCODING_CMD_FIRST,
            menu::ENCODING_CMD_LAST
        );
        assert_eq!(
            menu::encoding_cmd_index(last_id),
            Some(TextEncoding::MENU_CANDIDATES.len())
        );
    }

    // ─── フォルダー移動への追随（#1569）───────────────────────────────────

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// プレビューを開いた状態を作る。ホストは生成しない（描画先が無くても、何を出す対象に
    /// したかは `preview_shown` に出る）。
    fn state_with_preview_open() -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        state
    }

    /// フォルダー移動 1 回ぶん: 一覧を差し替え、`target` の行へカーソルを置く。
    fn navigate(state: &mut WindowState, items: Vec<FileItem>, target: &str) {
        DirectoryListingController::apply_items_to_pane(state, 0, items, Some(target), true)
            .expect("apply_items_to_pane should succeed");
    }

    /// 実機で**カーソルを動かしたとき**に飛ぶ通知（`ILVN_COMMAND_TARGET_CHANGED` →
    /// `listview_notify_handler`）の受け口を模す。この経路が生きていることが #1569 の前提
    /// （生きていても一覧の差し替えでは飛ばない）なので、テストでも同じ順序でなぞる。
    fn selection_changed(state: &mut WindowState) {
        PreviewController::update_for_selection(state, 0);
    }

    fn focused_index(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()?
            .get_focused_item_index()
    }

    fn shown(state: &WindowState) -> &PreviewShown {
        state
            .ui
            .layout_state
            .preview_shown
            .as_ref()
            .expect("プレビュー表示中なら対象が決まっているはず")
    }

    /// 移動前後でカーソルの表示 index が一致しても、プレビューが移動先の対象へ変わること
    /// （#1569 の再現。実機では `IDM_NAV_UP` で 2/2 回再現した）。
    ///
    /// 選択経路の通知（`ILVN_COMMAND_TARGET_CHANGED`）は `CommandTargetSummary` の差分でしか
    /// 飛ばず、要約は表示 index しか持たない。**index が一致する移動では 1 度も飛ばない**ので、
    /// 一覧の差し替え側で追随できていないと移動前のファイルが残る。
    #[test]
    fn preview_follows_the_new_listing_even_when_the_cursor_index_is_unchanged() {
        let mut state = state_with_preview_open();

        // 子フォルダー `zsub`: 表示 index 1 の inner.txt にカーソル。
        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "inner.txt",
        );
        // 実機では `↓` でカーソルを載せた時点で通知が飛び、ここが inner.txt になる。
        selection_changed(&mut state);
        assert_eq!(focused_index(&state), Some(1));
        assert!(
            matches!(shown(&state), PreviewShown::File { name, .. } if name == "inner.txt"),
            "移動前は inner.txt を出しているはず: {:?}",
            shown(&state)
        );

        // 親フォルダーへ戻る: 表示 index 1 は zsub（フォルダー）。
        navigate(&mut state, vec![mk_item("a.txt"), dir_item("zsub")], "zsub");
        assert_eq!(
            focused_index(&state),
            Some(1),
            "再現条件: 移動前後でカーソルの表示 index が一致すること"
        );
        assert!(
            matches!(shown(&state), PreviewShown::Folder { name, .. } if name == "zsub"),
            "移動先の zsub のフォルダー情報へ変わるべき（移動前の inner.txt が残ってはいけない）: {:?}",
            shown(&state)
        );
    }

    /// 同じ対象のままの再列挙（F5 / ファイル監視）ではプレビューを作り直さないこと。
    ///
    /// 作り直すと「読み込み中」が毎回挟まるうえ、文字コードの手動指定（#1361）が解除される。
    /// 世代（`preview_generation`）は生成・無効化のどちらでも進むので、進んでいないことが
    /// 「ジョブを投げ直していない」の観測点になる。
    #[test]
    fn re_listing_the_same_folder_does_not_regenerate_the_preview() {
        let mut state = state_with_preview_open();
        let items = || vec![mk_item("x.txt"), mk_item("inner.txt")];

        navigate(&mut state, items(), "inner.txt");
        let generation = state.ui.layout_state.preview_generation;
        // 手動指定を張った状態（表示中のテキストに対する #1361 の救済）を作る。
        state.ui.layout_state.preview_encoding_override = Some(TextEncoding::ShiftJis);

        navigate(&mut state, items(), "inner.txt");

        assert_eq!(
            state.ui.layout_state.preview_generation, generation,
            "同じ対象なのでプレビュー要求を投げ直さないこと"
        );
        assert_eq!(
            state.ui.layout_state.preview_encoding_override,
            Some(TextEncoding::ShiftJis),
            "同じファイルを見続けているあいだは文字コードの手動指定（#1361）が残ること"
        );
    }

    /// 対象が変われば（同じフォルダー内でカーソルが動いた等）作り直すこと。
    /// 上のテストだけだと「常に何もしない」実装でも緑になる。
    #[test]
    fn moving_to_another_file_regenerates_the_preview() {
        let mut state = state_with_preview_open();

        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "inner.txt",
        );
        let generation = state.ui.layout_state.preview_generation;
        state.ui.layout_state.preview_encoding_override = Some(TextEncoding::ShiftJis);

        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "x.txt",
        );

        assert_ne!(
            state.ui.layout_state.preview_generation, generation,
            "別のファイルへ移ったのでプレビューを出し直すこと"
        );
        assert_eq!(
            state.ui.layout_state.preview_encoding_override, None,
            "表示対象が変わったら文字コードの手動指定は解除されること（#1361）"
        );
    }

    /// 背景ペインの再列挙にプレビューを奪わせないこと。プレビューはアクティブペインの選択で
    /// 決まる（`ILVN_GOT_FOCUS` でペインを切り替えたときに初めて相手側を出す）。
    #[test]
    fn a_background_pane_listing_does_not_steal_the_preview() {
        let mut state = state_with_preview_open();
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::MockListView::new()));

        navigate(&mut state, vec![mk_item("inner.txt")], "inner.txt");
        selection_changed(&mut state);
        let before = shown(&state).clone();

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            1,
            vec![mk_item("other.txt")],
            Some("other.txt"),
            true,
        )
        .expect("apply_items_to_pane should succeed");

        assert_eq!(
            shown(&state),
            &before,
            "アクティブペイン（0）の対象を出したままであること"
        );
    }

    /// 生成中に閉じて開き直したら、捨てた対象を投入し直すこと（PR#1582 レビュー P2）。
    ///
    /// 閉じるときの `cancel_in_flight` はジョブを捨てるだけで、ホストには「読み込み中」が
    /// 残る。同一性を持ち越すと開き直しが重複排除で弾かれ、選択が動くまでそのまま固まる。
    #[test]
    fn reopening_the_pane_resubmits_the_target_whose_job_was_cancelled() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![mk_item("inner.txt")], "inner.txt");
        let generation = state.ui.layout_state.preview_generation;
        let null_window = HWND(std::ptr::null_mut());

        PreviewController::toggle(&mut state, null_window); // OFF: 生成中のジョブを捨てる
        assert!(!state.ui.layout_state.preview_visible);
        PreviewController::toggle(&mut state, null_window); // ON: 開き直す

        assert!(state.ui.layout_state.preview_visible);
        assert_ne!(
            state.ui.layout_state.preview_generation, generation,
            "捨てた対象は開き直しで投入し直すこと（「読み込み中」のまま固まらない）"
        );
    }

    /// 同じパス・同じサイズ・同じ更新日時でも、**見ているフォルダーが違えば別物**として出し直す
    /// こと。項目の `path` は FS によって接続情報を含まない（SFTP/FTP はリモート絶対パスその
    /// もの）ため、パスだけを鍵にすると別ホストの同名ファイルでプレビューが前の接続先のまま残る。
    #[test]
    fn the_same_path_in_another_folder_is_a_different_target() {
        let mut state = state_with_preview_open();

        navigate(&mut state, vec![mk_item("notes.txt")], "notes.txt");
        let first = shown(&state).clone();

        // 現在フォルダーだけを差し替える（項目は同じ path/size/更新日時のまま）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\other"),
            ));
        navigate(&mut state, vec![mk_item("notes.txt")], "notes.txt");

        assert_ne!(
            shown(&state),
            &first,
            "別のフォルダー（別 FS）の同名ファイルは同一視しないこと"
        );
    }

    /// 複数選択のダイジェストは件数と合計サイズだけで決まること（描画がその 2 値しか使わない）。
    /// 件数が変われば出し直し、内訳だけが入れ替わって合計が同じなら出し直さない。
    #[test]
    fn the_multi_selection_digest_is_keyed_by_count_and_total_size() {
        let two = PreviewController::desired_content(
            &state_with_preview_open(),
            0,
            &[mk_item("a.txt"), mk_item("b.txt")],
            None,
        );
        let two_other_names = PreviewController::desired_content(
            &state_with_preview_open(),
            0,
            &[mk_item("c.txt"), mk_item("d.txt")],
            None,
        );
        let three = PreviewController::desired_content(
            &state_with_preview_open(),
            0,
            &[mk_item("a.txt"), mk_item("b.txt"), mk_item("c.txt")],
            None,
        );

        assert!(matches!(two, PreviewShown::Multi { count: 2, .. }));
        assert_eq!(
            two, two_other_names,
            "件数も合計サイズも同じなら同じダイジェスト＝出し直さない"
        );
        assert_ne!(two, three, "件数が変われば出し直すこと");
    }

    /// 対象なし（空フォルダー）では現在フォルダーの情報を出し、フォルダーが変われば追随すること。
    /// 空フォルダー同士の移動はカーソルが両方 `None` で、選択経路の通知が最も飛びにくい形。
    #[test]
    fn an_empty_folder_shows_the_current_folder_and_follows_navigation() {
        let mut state = state_with_preview_open();

        DirectoryListingController::apply_items_to_pane(&mut state, 0, vec![], None, true)
            .expect("apply_items_to_pane should succeed");
        selection_changed(&mut state);
        let first = shown(&state).clone();
        assert!(
            matches!(first, PreviewShown::CurrentFolder { item_count: 0, .. }),
            "空フォルダーでは現在フォルダーの情報を出すこと: {first:?}"
        );

        // 別の空フォルダーへ移動する（現在パスだけが変わる）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\other"),
            ));
        DirectoryListingController::apply_items_to_pane(&mut state, 0, vec![], None, true)
            .expect("apply_items_to_pane should succeed");

        assert_ne!(
            shown(&state),
            &first,
            "移動先のフォルダー情報へ変わること（現在パスが対象の同一性に入っている）"
        );
    }
}
