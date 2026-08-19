//! ファイルタグ（#641 / #1317）の付与/解除と、タグ定義の管理ダイアログの起動。
//!
//! 付与の実体は [`TagManager`](crate::application::tag_manager::TagManager)、保存先は
//! `tags.toml`（[`TagRepository`](crate::infrastructure::tag_repository::TagRepository)）。
//! ここが担うのは「選択項目 → 正規 URL」「トグルの意味」「保存と再描画」の 3 つだけ。
//!
//! # 複数選択のトグル
//!
//! 選択の**全部**にそのタグが付いていれば外し、そうでなければ全部に付ける。「一部だけ付いて
//! いる」状態からは付ける側へ倒す——外す側へ倒すと、付けようとして押したのに何も付かず、
//! しかも既に付いていたものまで消える。メニューのチェックも同じ判定（全部に付いているときだけ
//! チェック）なので、見えている状態と押した結果が一致する。

use super::WindowState;
use crate::application::navigator::item_identity_key;
use crate::domain::tag::{Tag, TagId, TagStore};
use crate::presentation::components::toast_notification::ToastOptions;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONWARNING, MB_YESNO, MESSAGEBOX_RESULT, MessageBoxW,
};
use windows::core::HSTRING;

pub struct TagController;

impl TagController {
    /// 定義済みタグの一覧（表示順）。タグ機能が配線されていなければ空。
    ///
    /// メニュー構築と `WM_COMMAND` の受信が**同じ関数**を通ることで、帯 index と実際のタグの
    /// 対応が保たれる（#884 のテンプレート・#867 のユーザーコマンドと同じ作法）。
    pub fn tags(state: &WindowState) -> Vec<Tag> {
        state
            .ui
            .tags
            .store()
            .map(|store| store.tags())
            .unwrap_or_default()
    }

    /// アクティブペインで選択中の項目のタグキー一覧（重複なし・選択順）。
    ///
    /// 導出は表示側（`TagDecorator`）と共通の
    /// [`item_identity_key`](crate::application::navigator::item_identity_key)。覚えられない
    /// 場所（セクション見出しの配下など）の項目は落ちる。
    ///
    /// **1 回のメニュー構築につき 1 回だけ呼ぶこと。** 選択項目ごとにキーを組み直すので、
    /// タグの件数ぶん呼び直すと選択数 × タグ数の導出になる（大きなフォルダーで全選択して
    /// 右クリックすると体感で止まる）。
    pub fn selected_keys(state: &WindowState) -> Vec<String> {
        let idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[idx];
        let current = pane.get_current_path().clone();
        let mut keys: Vec<String> = Vec::new();
        for item in pane.get_selected_file_items() {
            if let Some(key) = item_identity_key(&current, &item)
                && !keys.contains(&key)
            {
                keys.push(key);
            }
        }
        keys
    }

    /// `keys` の**全部**に `tag` が付いているか（メニューのチェック状態）。
    ///
    /// `keys` が空なら偽。空を真にすると、何も選んでいないのに全項目チェック済みに見える。
    ///
    /// キーを引数で受けるのは、メニュー構築が [`selected_keys`](Self::selected_keys) を
    /// 1 回だけ呼んで使い回すため（上記の理由）。
    pub fn all_have(state: &WindowState, keys: &[String], tag: &TagId) -> bool {
        let Some(store) = state.ui.tags.store() else {
            return false;
        };
        !keys.is_empty()
            && keys
                .iter()
                .all(|key| store.tags_for(key).iter().any(|t| &t.id == tag))
    }

    /// タグ帯（[`TAG_CMD_FIRST`](crate::presentation::components::menu::TAG_CMD_FIRST)）の
    /// 項目が選ばれたときの処理。`index` は [`tags`](Self::tags) の並び順。
    pub fn handle_toggle_tag(state: &mut WindowState, index: usize) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let Some(tag) = Self::tags(state).into_iter().nth(index) else {
            // メニューを組んだ後にタグが消えた場合。何もしないのが正しい（index を詰めて
            // 別のタグへ倒すと、選んだのと違うタグが付く）。
            return;
        };
        let keys = Self::selected_keys(state);
        if keys.is_empty() {
            return;
        }
        let remove = keys
            .iter()
            .all(|key| store.tags_for(key).iter().any(|t| t.id == tag.id));
        let mut changed = false;
        for key in &keys {
            changed |= if remove {
                store.unassign(key, &tag.id)
            } else {
                store.assign(key, &tag.id)
            };
        }
        if changed {
            Self::persist_and_refresh(state);
        }
    }

    /// タグの管理（作成・改名・色変更・削除）ダイアログを開く。
    pub fn handle_manage_tags(state: &mut WindowState, window: HWND) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let changed = crate::presentation::dialogs::tag_manage_dialog::show(window, &store, h_font);
        if changed {
            Self::persist_and_refresh(state);
        }
    }

    /// 実体が見つからない付与を掃除する（#1319）。
    ///
    /// 移動・リネーム・恒久削除はアプリ側で追従する（[`TagFollowPlan`]）が、アプリの外で
    /// 消された・動かされたアイテムのキーは残り続ける。**列挙のたびに自動で落とす形は採らない**
    /// ——未接続のドライブや未ログインのクラウドでは実体の有無を確かめられず、そこを「無い」と
    /// 読むとその場所のタグが一斉に消える。利用者が明示的に始めたときだけ走らせる。
    ///
    /// **キー → FS の解決は UI スレッドで済ませ、実体の有無だけを背景スレッドへ出す。** 解決は
    /// スキームのレジストリを引くだけで I/O を伴わないのに対し、`exists` は到達できない NAS で
    /// 1 件が数十秒ブロックしうる（#881 / #1192）。掃除を選んだだけでウィンドウが固まっては
    /// 掃除にならない。
    ///
    /// **FS を解決できないキーは対象から外す。** 未ログインのクラウド・未設定の接続先を
    /// 「無い」と読むと同じ事故になる（集約ビューがそのキーを黙って落とすのと同じ判断, #1318）。
    ///
    /// [`TagFollowPlan`]: crate::application::tag_follow::TagFollowPlan
    pub fn handle_sweep_missing(state: &mut WindowState, window: HWND) {
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let idx = state.ui.pane_manager.active_pane_index();
        let mut targets: Vec<(
            String,
            std::sync::Arc<dyn crate::domain::FileSystem>,
            PathBuf,
        )> = Vec::new();
        for key in store.assigned_keys() {
            let vpath = VirtualPath::from_string(&key);
            // 実体を持たない場所（手編集された `tags.toml` の `tag://…` 等）は確かめようがない。
            if vpath.is_synthetic_view() {
                continue;
            }
            let Ok(fs) = state.ui.pane_manager.panes[idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vpath)
            else {
                continue;
            };
            targets.push((key, fs, vpath.fs_boundary_path()));
        }
        if targets.is_empty() {
            Self::finish_sweep(state, window, Vec::new());
            return;
        }
        let hwnd_val = window.0 as isize;
        std::thread::spawn(move || {
            let missing: Vec<String> = targets
                .into_iter()
                .filter(|(_, fs, path)| !fs.exists(path))
                .map(|(key, _, _)| key)
                .collect();
            let hwnd = HWND(hwnd_val as *mut std::ffi::c_void);
            post_app_message(hwnd, AppMessage::TagSweepFinished(missing));
        });
    }

    /// 掃除の走査結果を受け取り、**件数を出して確認してから**落とす（#1319）。
    ///
    /// 履歴（`undo_stack`）には積まない。付け外しと同じくタグの付与そのものの編集で、
    /// ファイル操作の厳密逆順に混ぜる種類の変更ではない。取り返しは効かないので、確認を
    /// 挟むのはそのため。
    pub fn finish_sweep(state: &mut WindowState, window: HWND, keys: Vec<String>) {
        use crate::application::tag_follow::{self, TagKeyChange};

        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let changes: Vec<TagKeyChange> = keys
            .into_iter()
            .filter_map(|key| {
                let tags = store.assigned_ids(&key);
                (!tags.is_empty()).then_some(TagKeyChange::Forgotten { key, tags })
            })
            .collect();
        if changes.is_empty() {
            Self::toast(
                state,
                ToastOptions::info(crate::fl!("toast-tags-sweep-none")),
            );
            return;
        }
        if !confirm_sweep(window, changes.len()) {
            return;
        }
        if tag_follow::apply_all(&store, &changes) {
            Self::persist_and_refresh(state);
        }
        Self::toast(
            state,
            ToastOptions::info(crate::fl!(
                "toast-tags-sweep-done",
                count = changes.len().to_string()
            )),
        );
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }

    /// `tags.toml` へ保存し、タグを見せている場所を追従させる。
    ///
    /// 普通の一覧はモデルを組み直さない。装飾器は `Arc` 越しに同じストアを見ているので、
    /// 再描画するだけで新しい付与が出る（#865 / #479 の色表更新と同じ理屈）。
    ///
    /// **横断集約ビュー（`tag://`, #1318）だけは再描画では足りない。** あちらは付与そのものが
    /// 行の集合なので、列挙し直さないと付けた項目が現れず、外した項目が残る。「タグ」見出しの
    /// 一覧（`tag://`）とツリーの子も、タグの作成・改名・削除で並びが変わる。合成ビューは
    /// ファイル監視の対象外（疑似パスは watcher に載らない）なので、ピン留めと同じく
    /// 変更したこちら側から明示的に追従させる（#657 の `refresh_pinned_listings`）。
    ///
    /// **保存の失敗はログに落とさず利用者へ見せる。** 変更は先にメモリ上へ入っているので、
    /// 黙って続けると画面には成功として出たまま、そのセッションのタグが次回起動で消える
    /// （exe の隣が書き込み不可・ディスク枯渇・退避に失敗して保存を止めている場合に起こる）。
    /// 「消えたこと」に気づけるのが次の起動時では遅い。
    pub(super) fn persist_and_refresh(state: &mut WindowState) {
        let failure = match (state.ui.tags.store(), &state.services.tag_repository) {
            (Some(store), Some(repo)) => repo.save(&store.snapshot()).err(),
            // ストアかリポジトリが無い＝タグ機能が配線されていない（テスト等）。
            _ => None,
        };
        if let Some(e) = failure {
            log::warn!("Failed to save tags: {e:?}");
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::error(crate::fl!("toast-tags-save-failed")));
            }
        }
        super::FileOperationController::invalidate_all_list_views(state);
        Self::refresh_tag_views(state);
    }

    /// タグを**行の集合として**見せている場所を追従させる（#1318）。
    ///
    /// 対象は 2 つ——「タグ」見出しとその配下（`tag://` / `tag://{id}`）を開いているペインと、
    /// ツリーの「タグ」セクションの子。どちらも合成ビューでファイル監視が効かない。
    fn refresh_tag_views(state: &mut WindowState) {
        let targets: Vec<usize> = (0..state.ui.pane_manager.panes.len())
            .filter(|&i| {
                let current = state.ui.pane_manager.panes[i].get_current_path();
                current.is_tag_query() || crate::presentation::utils::is_tag_root(current)
            })
            .collect();
        for i in targets {
            let _ = super::NavigationController::refresh_pane(state, i, None);
        }
        super::TreeController::refresh_tag_section(state);
    }
}

/// 掃除の確認。件数を出すのは、1 件と 200 件とで判断が変わるため（タグ削除の確認と同じ形）。
fn confirm_sweep(window: HWND, count: usize) -> bool {
    let text = crate::fl!("dialog-tags-sweep-confirm", count = count.to_string());
    let title = crate::fl!("dialog-tags-sweep-confirm-title");
    let result = unsafe {
        MessageBoxW(
            Some(window),
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_YESNO | MB_ICONWARNING,
        )
    };
    result == MESSAGEBOX_RESULT(6) // IDYES
}
