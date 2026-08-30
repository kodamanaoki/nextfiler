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
//!
//! # クイック付与（#1410）
//!
//! [`open_quick_popup`](TagController::open_quick_popup) は同じタグ一覧をポップアップへ並べ、
//! 先頭 9 件に数字キーのアクセラレータを付ける。**選ばれた項目は帯 id のまま通常の
//! `WM_COMMAND` ディスパッチへ戻す**ので、トグルの意味論はここに 1 つしかない。
//! [`handle_clear_tags`](TagController::handle_clear_tags) は「付いているタグを全部外す」で、
//! 個々のトグルを繰り返す代わりの一発操作。

use super::WindowState;
use super::popup_host::{self, PopupRequest};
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

    /// `keys` の**どれか 1 つでも**タグが付いているか（「すべてのタグを外す」の可否）。
    ///
    /// [`all_have`](Self::all_have) と同じく、キーは呼び出し側が 1 回だけ求めたものを渡す。
    pub fn any_tagged(state: &WindowState, keys: &[String]) -> bool {
        let Some(store) = state.ui.tags.store() else {
            return false;
        };
        keys.iter().any(|key| !store.assigned_ids(key).is_empty())
    }

    /// ポップアップ / サブメニューに出すタグ 1 件のラベル（#1410）。
    ///
    /// 番号付けと `&` の逃がし方は**動的に並べるポップアップで共通**なので
    /// [`numbered_label`](crate::presentation::components::menu_builder::numbered_label) が
    /// 単独で持つ（開くアプリの選択メニュー #1919 と同じ規約で並べる）。
    pub fn menu_label(index: usize, name: &str) -> String {
        crate::presentation::components::menu_builder::numbered_label(index, name)
    }

    /// タグのクイック付与ポップアップを開く（#1410）。
    ///
    /// 項目は右クリックの「タグ」サブメニューとまったく同じ帯（`TAG_CMD_FIRST`）で振り、
    /// 選ばれた id は [`popup_host::forward_as_command`] で通常のディスパッチへ戻す。
    /// **トグルの意味論をここへ写さない**ためで、付ける / 外すの判断は
    /// [`handle_toggle_tag`](Self::handle_toggle_tag) 1 か所に残る。
    ///
    /// 転送が同期送信（`SendMessageW`）なのが効いている——ポップアップが閉じてから
    /// `WM_COMMAND` が捌かれるまでにメッセージが 1 通も挟まらないので、受信側が引き直す
    /// タグ一覧は並べたときと同じものになる（並び順 index を帯に載せる #1440 の条件）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub unsafe fn open_quick_popup(window: HWND) {
        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let keys = match Self::targets(state) {
                        Ok(keys) => keys,
                        Err(reason) => {
                            Self::warn(state, reason);
                            return None;
                        }
                    };
                    let anchor = popup_host::active_list_anchor(state, window);
                    let builder = Self::build_quick_menu(state, &keys)?;
                    Some(PopupRequest::new(builder, window, anchor))
                },
                // 転送はホストが借用を閉じてから走らせる（`act` の中で送ると、同期送信が
                // また `wnd_proc` へ再入して `&mut WindowState` が重なる）。`unsafe` は外側の
                // ブロックが覆う——閉包の本体は字句上その中にある。
                |_state, cmd, ()| move || popup_host::forward_as_command(window, cmd),
            );
        }
    }

    /// クイック付与ポップアップの項目を積む。
    ///
    /// 並びとチェックの規則は右クリックの「タグ」サブメニューと同じ（`tags_submenu`）。
    /// 違うのはラベルの番号と、末尾に「すべてのタグを外す」を置くことだけ。
    /// **キーは呼び出し側が 1 回だけ求めたものを渡す**（[`selected_keys`](Self::selected_keys) の
    /// doc）。ここで求め直すと、可否判定のぶんと合わせて 1 回開くごとに 2 度導出することになる。
    fn build_quick_menu(
        state: &WindowState,
        keys: &[String],
    ) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
        use crate::presentation::components::menu::{TAG_CMD_CAPACITY, TAG_CMD_FIRST};
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;

        let theme = &state.ui.theme_state.theme;
        let mut builder = MenuBuilder::new_popup()
            .ok()?
            .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
            .with_style(MenuPopupStyle::from_theme(theme));

        let tags = Self::tags(state);
        let shown = tags.len().min(TAG_CMD_CAPACITY);
        if shown == 0 {
            // 0 件でも開く。「タグの管理...」が同じポップアップにあるので、ここから作れる。
            builder = builder.add_disabled_item(0, &crate::fl!("menu-tags-empty"));
        } else {
            for (index, tag) in tags[..shown].iter().enumerate() {
                let checked = Self::all_have(state, keys, &tag.id);
                builder = builder.add_check_item(
                    TAG_CMD_FIRST + index,
                    &Self::menu_label(index, &tag.name),
                    checked,
                    true,
                );
            }
        }
        let builder = Self::add_clear_item(builder.add_separator(), state, keys);
        Some(builder.add_item(
            crate::presentation::components::menu::IDM_TAGS_MANAGE,
            &crate::fl!("menu-tags-manage"),
        ))
    }

    /// 「すべてのタグを外す」を積む（#1410）。付いているタグが 1 つも無ければ無効項目。
    ///
    /// クイック付与ポップアップと右クリックの「タグ」サブメニューの**両方**がここを通る。
    /// 可否の判定を 2 か所に書くと、片方だけ押せる状態が生まれる。
    pub fn add_clear_item(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        state: &WindowState,
        keys: &[String],
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        use crate::presentation::components::menu::IDM_TAGS_CLEAR;

        let label = crate::fl!("menu-tags-clear");
        if Self::any_tagged(state, keys) {
            builder.add_item(IDM_TAGS_CLEAR, &label)
        } else {
            builder.add_disabled_item(IDM_TAGS_CLEAR, &label)
        }
    }

    /// 選択項目に付いているタグを**すべて**外す（#1410）。
    ///
    /// 付け外しと同じくトグルの一種なので、確認は挟まず履歴にも積まない（付け直せる）。
    /// 対象はタグ帯のトグルとまったく同じ「アクティブペインの選択」。
    pub fn handle_clear_tags(state: &mut WindowState) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let keys = match Self::targets(state) {
            Ok(keys) => keys,
            Err(reason) => {
                Self::warn(state, reason);
                return;
            }
        };
        let mut changed = false;
        for key in keys {
            let ids = store.assigned_ids(&key);
            if ids.is_empty() {
                continue;
            }
            changed |= store.unassign_all(&key, &ids);
        }
        if changed {
            Self::persist_and_refresh(state);
        }
    }

    /// 付け外しの対象キー。できないときは理由を返す（#1410）。
    ///
    /// **可否とキーを 1 つの呼び出しで返す**のが肝。可否だけを返す形にすると、呼び出し側が
    /// キーをもう一度求めることになり、1 回開くごとに選択数 × 2 の導出になる
    /// （[`selected_keys`](Self::selected_keys) の doc）。
    ///
    /// **押せる場所（コマンドパレット・`[keybindings]`）からは黙って落とさない。** 右クリックの
    /// サブメニューは条件が揃わなければ**出ない**ので理由が要らないが、キーやパレットからは
    /// いつでも起動でき、何も起きないと「効かないキー」に見える。
    fn targets(state: &WindowState) -> Result<Vec<String>, TagBlocked> {
        if !state.ui.tags.is_active() {
            return Err(TagBlocked::Disabled);
        }
        let idx = state.ui.pane_manager.active_pane_index();
        // ごみ箱の中の項目は元の場所へ戻る前提のもので、今のパスに付けても復元後には残らない
        // （右クリックの「タグ」サブメニューを出さないのと同じ判定）。
        if state.ui.pane_manager.panes[idx]
            .get_current_path()
            .is_recycle_bin()
        {
            return Err(TagBlocked::RecycleBin);
        }
        let keys = Self::selected_keys(state);
        if keys.is_empty() {
            return Err(TagBlocked::NoTarget);
        }
        Ok(keys)
    }

    fn warn(state: &mut WindowState, reason: TagBlocked) {
        let message = match reason {
            TagBlocked::Disabled => crate::fl!("toast-tags-disabled"),
            TagBlocked::RecycleBin => crate::fl!("toast-tags-recycle-bin"),
            TagBlocked::NoTarget => crate::fl!("toast-tags-no-target"),
        };
        Self::toast(state, ToastOptions::warning(message));
    }

    /// タグの管理（作成・改名・色変更・削除）ダイアログを要求する。
    ///
    /// **ここでは開かず投函する**（#1940）。この関数は `&mut WindowState` を握っており、
    /// ダイアログのモーダルループはその借用と重なる。開くのは [`Self::open_manage`]。
    /// タグが無効なら投函しない（開いても中身が無い）。
    pub fn handle_manage_tags(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, ModalDialogKind, post_app_message,
        };

        if state.ui.tags.store().is_none() {
            return;
        }
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::TagManage),
        );
    }

    /// タグ管理ダイアログを開く（[`ModalDialogKind::TagManage`] の配送先, #1940）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——ストア（`Rc`/`Arc` の写し）とフォントを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、変更があれば保存と再描画をする。
    ///
    /// [`ModalDialogKind::TagManage`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TagManage
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_manage(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // 区間 1。
        let Some((store, h_font)) = (unsafe { popup_host::state_of(window) }).and_then(|state| {
            Some((
                state.ui.tags.store().cloned()?,
                state.ui.theme_state.h_font.unwrap_or_default(),
            ))
        }) else {
            return;
        };
        // 区間 2。
        let changed = crate::presentation::dialogs::tag_manage_dialog::show(window, &store, h_font);
        if !changed {
            return;
        }
        // 区間 3。窓が壊れていれば取り直しで止まる。
        if let Some(state) = unsafe { popup_host::state_of(window) } {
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

/// タグを付け外しできない理由（#1410）。
///
/// 右クリックの「タグ」サブメニューは条件が揃わなければ出ないので理由が要らないが、
/// コマンドパレットと `[keybindings]` からはいつでも起動できる。そちらで黙って何も起きないと
/// 「効かないキー」に見えるため、理由をトーストで返す。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TagBlocked {
    /// `[tags] enabled = false`（利用者自身のオプトアウト）、またはタグ機能が未配線。
    Disabled,
    /// ごみ箱の中。今のパスに付けても復元後には残らない。
    RecycleBin,
    /// 選択が無い、または覚えられない場所の項目しか選ばれていない。
    NoTarget,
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

#[cfg(test)]
mod tests {
    use super::TagController;
    use crate::presentation::components::popup_menu::layout;

    /// 先頭 9 件だけが数字キーで選べること（#1410）。
    ///
    /// 見るのは `menu_label` の出力そのものではなく、**ポップアップが実際に引く読み手**
    /// （`layout::mnemonic`）が返す文字。ラベルの綴り方（`&1 名前` か `名前(&1)` か）を変えても
    /// 「1 を押せばこの項目」が保たれているかで測るため。
    #[test]
    fn the_first_nine_tags_answer_to_the_number_keys() {
        for index in 0..9 {
            let label = TagController::menu_label(index, "作業中");
            let want = char::from_digit(index as u32 + 1, 10);
            assert_eq!(
                layout::mnemonic(&label),
                want,
                "index={index} のラベル {label:?} が数字キーに応じない"
            );
        }
    }

    /// 10 件目以降は番号を持たず、従来どおり名前の先頭文字がアクセラレータになること。
    ///
    /// `&10` と書くと打鍵の 1 文字目が `1` になり、1 件目と取り合いになる。
    #[test]
    fn the_tenth_tag_onward_falls_back_to_the_first_letter() {
        let label = TagController::menu_label(9, "resume");
        assert!(!label.contains('&'), "10 件目に番号が付いている: {label:?}");
        assert_eq!(layout::mnemonic(&label), Some('r'));
    }

    /// タグ名の `&` が画面から消えず、アクセラレータも奪わないこと。
    ///
    /// 逃がさないと `A&B` は「AB」と描かれ、`B` がその項目のアクセラレータになる——番号を
    /// 振った項目でも `mnemonic` は**最初の** `&` を読むので、番号のほうが無効になる。
    #[test]
    fn an_ampersand_in_a_tag_name_is_escaped() {
        let numbered = TagController::menu_label(0, "A&B");
        assert_eq!(numbered, "&1 A&&B");
        assert_eq!(layout::mnemonic(&numbered), Some('1'));

        // 番号の付かない側も同じ。ここを逃がし忘れると `B` が拾われる。
        let plain = TagController::menu_label(9, "A&B");
        assert_eq!(plain, "A&&B");
        assert_eq!(layout::mnemonic(&plain), Some('A'));
    }
}
