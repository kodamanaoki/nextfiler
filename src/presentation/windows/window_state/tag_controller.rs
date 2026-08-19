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
use windows::Win32::Foundation::HWND;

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
    pub fn handle_toggle_tag(state: &mut WindowState, index: usize, window: HWND) {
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
            Self::persist_and_refresh(state, window);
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
            Self::persist_and_refresh(state, window);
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
    fn persist_and_refresh(state: &mut WindowState, _window: HWND) {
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
