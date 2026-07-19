//! プレビューペインの制御（#795 Phase B）。
//!
//! 選択ファイル → 非同期プレビュー生成（[`crate::application::preview`]）→ ホスト描画
//! （[`crate::presentation::components::preview_host::PreviewHost`]）を仲介する。選択が変わるたびに
//! 世代を進めて旧ジョブをキャンセルし、遅延到着した結果を破棄する（サムネイルの
//! `ViewportRolesUpdater` と同じ陳腐化戦略を単一ターゲット向けに簡約したもの）。
//!
//! 表示面は非永続の右ドッキングペイン。幅/ON-OFF の永続化と詳細情報は #796 が担う。

use crate::application::preview::{MetaReason, PreviewRequest, PreviewResult};
use crate::domain::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::preview_host::{PreviewContent, PreviewHost};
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
        } else {
            Self::cancel_in_flight(state);
        }
        Self::relayout(state, window);
        if now_on {
            Self::update_for_selection(state, state.ui.pane_manager.active_pane_index);
        }
    }

    /// 選択変更時に呼ぶ（`ILVN_COMMAND_TARGET_CHANGED`）。プレビュー表示中なら、指定ペインの
    /// フォーカス項目でプレビュー生成を投入する。非表示時・非ファイル時は何もしない/メッセージ表示。
    pub fn update_for_selection(state: &mut WindowState, pane_index: usize) {
        if !state.ui.layout_state.preview_visible {
            return;
        }
        if pane_index >= state.ui.pane_manager.panes.len() {
            return;
        }

        // フォーカス項目を取得（無ければ「項目なし」表示）。
        let item = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| {
                lv.get_focused_item_index()
                    .and_then(|index| lv.item_at(index as usize))
            });
        // プレビュー対象はファイルのみ（ディレクトリ/親は対象外）。
        let item = item.filter(|it| !it.file_type.is_dir() && it.file_type != FileType::ParentDir);
        let Some(item) = item else {
            // 対象なしへ遷移: 旧要求を無効化（世代++ ＋ in-flight キャンセル）してから空表示にする。
            // これをしないと、直前ファイルのジョブが完了した際に同一世代の結果が採用され、
            // 「項目なし」を古いファイル内容で上書きしてしまう（レビュー P1）。
            Self::invalidate(state);
            Self::show_message(state, crate::fl!("preview-empty"));
            return;
        };

        let fs = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .navigator
            .get_current_fs();
        let path_str = item.path.to_string_lossy();
        // is_virtual 判定（pane_controller と同じヒューリスティック）。
        let is_virtual = path_str.starts_with("https://")
            || path_str.starts_with("gdrive://")
            || (item.path.is_relative() && !VirtualPath::is_shell_parsing_name(&path_str));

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
        // 生成中は「読み込み中」を出す（画像/テキストの体感遅延を埋める）。
        Self::show_message(state, crate::fl!("preview-loading"));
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
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(content);
        }
    }

    /// プレビュー表示中に選択が消えた/フォルダー移動した等でクリアする。
    pub fn clear(state: &mut WindowState) {
        Self::invalidate(state);
        Self::show_message(state, crate::fl!("preview-empty"));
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
    fn invalidate(state: &mut WindowState) {
        Self::bump_generation(state);
        Self::cancel_in_flight(state);
    }

    /// ホスト未生成なら生成する。
    fn ensure_host(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.preview_host.is_none()
            && let Ok(host) = PreviewHost::create(window)
        {
            state.ui.ui_components.preview_host = Some(host);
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

/// バイト数を人間可読な文字列へ整形する（プレビューのメタ行用）。
fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
