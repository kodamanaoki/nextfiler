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
//! ## 描画先は 1 つ（#40）
//!
//! 表示面は右ペインのほかに Quick Look ポップアップ（[`QuickLookController`]）があるが、両方へ
//! 同時に描くことはせず、**Quick Look が開いていればそちらだけへ描く**（[`Self::target_host`]）。
//! [`PreviewContent`] は画像の DIB ハンドルや IPreviewHandler の一時ディレクトリ guard を
//! 所有していて複製できず、2 面へ配るには生成ジョブを 2 本走らせるしかないため。休止した右ペインには
//! 代わりに「Quick Look に表示中」の断りを出し、Quick Look を閉じた時点で現在の選択から復帰させる。
//!
//! [`QuickLookController`]: super::QuickLookController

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
use crate::presentation::windows::window_state::layout_state::PreviewTextSource;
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
        } else if state.ui.ui_components.quick_look.is_none() {
            // Quick Look（#40）が開いている間は描画先がそちらに残るので、生成中ジョブは止めない。
            Self::cancel_in_flight(state);
        }
        Self::relayout(state, window);
        if now_on {
            if state.ui.ui_components.quick_look.is_some() {
                // 描画先は Quick Look 側なので、開いたばかりの右ペインには休止の断りを出す（#40）。
                Self::show_side_pane_standby(state);
            } else {
                Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
            }
        }
    }

    /// 選択変更時に呼ぶ（`ILVN_COMMAND_TARGET_CHANGED`）。プレビュー表示中なら選択状態に応じて
    /// 表示を切り替える（#796）:
    /// - 2 件以上選択 → 「N 個選択・合計サイズ」ダイジェスト。
    /// - 単一ファイル → 内容プレビュー（非同期）＋詳細情報（同期）。
    /// - フォルダー/対象なし → フォルダー情報（アイコン＋名前＋項目数）。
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
        Self::set_quick_look_title(state, &item.name);
        if let Some(host) = Self::target_host(state) {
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
        Self::set_quick_look_title(state, &msg);
        if let Some(host) = Self::target_host(state) {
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
            let title = current
                .file_name()
                .unwrap_or_else(|| current.to_string_lossy().to_string());
            // 項目数（`..` を除く）。`..` があれば必ず先頭なので、総数から先頭分だけ差し引く（O(1)）。
            let item_count = pane
                .active_tab()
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
                .unwrap_or(0);
            let current_pb = std::path::PathBuf::from(current.to_string_lossy().to_string());
            let icon_path = (!Self::path_is_virtual(&current_pb)).then_some(current_pb);
            let lines = vec![
                crate::fl!("file-type-dir"),
                crate::fl!("preview-folder-items", count = item_count.to_string()),
            ];
            (title, icon_path, lines)
        };
        Self::set_quick_look_title(state, &title);
        if let Some(host) = Self::target_host(state) {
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
            title: item.name.clone(),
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
        if let Some(host) = Self::target_host(state) {
            host.set_content(content);
        }
    }

    // ─── 文字コードの手動指定（#1361）─────────────────────────────────────

    /// 「文字コードを指定して再表示」（`IDM_PREVIEW_ENCODING`）。候補のポップアップを出し、
    /// 選ばれた文字コードで**読み直さずに**復号し直す。
    ///
    /// テキストを表示していないときはトーストで返す。有効条件（`Command::enabled`）で塞がないのは
    /// #867 と同じ理由で、`CommandContext` にプレビューの内部状態を持ち込まないため。
    pub fn open_encoding_menu(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        // 描画先が 1 つも無い（右ペイン非表示かつ Quick Look も閉じている）なら、復号元が残って
        // いても指定のしようがない。ペインを閉じても `preview_text_source` はそのままなので、
        // ここを見ないと「メニューは開くのに何も起きない」になる。
        let source = Self::is_active(state)
            .then(|| state.ui.layout_state.preview_text_source.clone())
            .flatten();
        let Some(source) = source else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-encoding-unavailable"
                )));
            }
            return;
        };
        let current = state.ui.layout_state.preview_encoding_override;
        let Some(index) = Self::show_encoding_menu(state, window, &source, current) else {
            return;
        };
        let Some(choice) = Self::encoding_for_index(index) else {
            return;
        };
        Self::apply_encoding(state, choice);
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

    /// 候補のポップアップを出し、選ばれた項目の index を返す。閉じただけなら `None`。
    ///
    /// 表示位置は**描画先ホストの左上**にする。コマンドパレットやキーからも開くので、マウス
    /// カーソル位置に出すと「別モニターのどこか」に開きうる（#867 と同じ判断）。右クリックで
    /// 開いた場合もプレビューの角なので、目線からは遠くない。
    fn show_encoding_menu(
        state: &mut WindowState,
        window: HWND,
        source: &PreviewTextSource,
        current: Option<TextEncoding>,
    ) -> Option<usize> {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;

        let anchor = Self::popup_anchor(state, window);
        let mut builder = MenuBuilder::new_popup()
            .ok()?
            .with_icon_style(MenuIconStyle::from_tokens(
                state.ui.theme_state.theme.colors(),
                state.ui.theme_state.theme.scale(16),
            ))
            .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));

        // 先頭は「自動判別へ戻す」。判別結果を併記して、戻したときに何になるかを見せる。
        builder = builder.add_check_item(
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

        let cmd = builder.show_popup(window, anchor.0, anchor.1);
        let h_menu = builder.build();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyMenu(h_menu);
        }
        cmd.ok().and_then(menu::encoding_cmd_index)
    }

    /// ポップアップを出す画面座標（描画先ホストの左上から少し内側）。ホストがまだ無ければ
    /// ウィンドウの左上へ落とす。
    fn popup_anchor(state: &mut WindowState, window: HWND) -> (i32, i32) {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let offset = state.ui.theme_state.theme.scale(8);
        let target = Self::target_host(state)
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
        if let Some(host) = Self::target_host(state) {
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

    /// プレビュー表示中に選択が消えた/フォルダー移動した等でクリアする。詳細ストリップも消す。
    pub fn clear(state: &mut WindowState) {
        Self::invalidate(state);
        if let Some(host) = Self::target_host(state) {
            host.set_details(None);
        }
        Self::show_message(state, crate::fl!("preview-empty"));
    }

    /// プレビュー内容の生成が要るか。右ペインが可視、または Quick Look（#40）が開いているとき。
    pub fn is_active(state: &WindowState) -> bool {
        state.ui.layout_state.preview_visible || state.ui.ui_components.quick_look.is_some()
    }

    /// 現在の描画先ホスト。**Quick Look が開いていればそちらが優先**で、右ペインは休止する（#40）。
    ///
    /// 内容（[`PreviewContent`]）は所有物（画像 DIB・一時ディレクトリ guard）を含んでいて複製
    /// できないため、両面へ同時に配ることはできない。この関数が「今どこへ描くか」の単一の答えを
    /// 与え、生成経路（[`Self::show_file`] 以下）はどちらへ描いているかを知らずに済む。
    fn target_host(state: &mut WindowState) -> Option<&mut PreviewHost> {
        if state.ui.ui_components.quick_look.is_some() {
            return state
                .ui
                .ui_components
                .quick_look
                .as_mut()
                .and_then(|q| q.host());
        }
        state.ui.ui_components.preview_host.as_mut()
    }

    /// Quick Look のキャプションへ対象名を出す（開いていなければ何もしない）。
    fn set_quick_look_title(state: &mut WindowState, title: &str) {
        if let Some(q) = state.ui.ui_components.quick_look.as_ref() {
            q.set_title(title);
        }
    }

    /// Quick Look が開いている間、右ペイン（可視なら）へ休止中の断りを出す（#40）。
    ///
    /// 描画先が Quick Look へ移るため、何もしないと右ペインには直前の内容が取り残される。
    /// Quick Look を開いたときと、Quick Look が開いている状態で右ペインを ON にしたときに呼ぶ。
    pub fn show_side_pane_standby(state: &mut WindowState) {
        if !state.ui.layout_state.preview_visible {
            return;
        }
        let msg = crate::fl!("preview-quick-look-active");
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(None);
            host.set_content(PreviewContent::Message(msg));
        }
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
    /// Quick Look を閉じて描画先が 1 つも無くなったときにも外から呼ぶ（#40）。
    pub fn invalidate(state: &mut WindowState) {
        Self::bump_generation(state);
        Self::cancel_in_flight(state);
        // 表示していたテキストはもう対象ではないので、文字コードの指定も一緒に捨てる（#1361）。
        Self::forget_text_source(state);
    }

    /// ホスト未生成なら生成する。配色は生成時点のテーマから導出して渡す（#1109）。以降のテーマ
    /// 変更は `LayoutController::apply_theme_all` が `PreviewHost::apply_theme` で配る。
    fn ensure_host(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.preview_host.is_none() {
            let colors = PreviewColors::from_tokens(state.ui.theme_state.theme.colors());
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
        if let Some(host) = Self::target_host(state) {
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
            title: m.display_name,
            lines,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
