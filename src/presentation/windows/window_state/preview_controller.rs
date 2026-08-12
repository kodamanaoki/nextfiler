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

use crate::application::preview::{MetaReason, PreviewRequest, PreviewResult};
use crate::domain::FileType;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::preview_host::{
    PreviewColors, PreviewContent, PreviewDetails, PreviewHost,
};
use crate::presentation::utils::format_size;
use crate::presentation::windows::window_state::WindowState;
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

        // 世代を進め、旧ジョブをキャンセルしてから新規投入する。
        let target = Self::bump_generation(state);
        Self::cancel_in_flight(state);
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
        let content = Self::map_result(payload.result);
        if let Some(host) = Self::target_host(state) {
            host.set_content(content);
        }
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
            PreviewResult::Text(t) => {
                let mut body = t.text;
                if t.truncated {
                    body.push_str("\n\n");
                    body.push_str(&crate::fl!("preview-truncated"));
                }
                PreviewContent::Text(body)
            }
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
