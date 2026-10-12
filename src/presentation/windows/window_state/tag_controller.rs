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
//!
//! # 自動付与ルールとの住み分け（#1455）
//!
//! **付け外しが動かせるのは手動付与だけ**で、ルールが配るタグ
//! （[`tag_rule`](crate::application::tag_rule)）は付与表に無いので外しようがない。そこで
//! メニューは「押しても見えているものが変わらない」項目を**チェック付きの無効項目**として
//! 出す（[`menu_state`](TagController::menu_state)）。押せるのに何も起きない項目を残すと、
//! 「外したのにバッジが消えない」という壊れて見える状態になる。
//!
//! 「すべてのタグを外す」も手動付与だけを落とす。ルールを止めたいならルールを直すのが筋で、
//! 項目ごとの操作で条件を上書きできる形にすると、どちらが効いているのか追えなくなる。

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::application::item_model::MetadataKey;
use crate::application::navigator::{item_identity_key, scope_witness};
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::FileItem;
use crate::domain::fs_resolver::{LocationFileSystemResolver, ScopedLocationResolver};
use crate::domain::tag::{Tag, TagId, TagStore};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use std::path::{Path, PathBuf};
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

    /// アクティブペインで選択中の項目（重複なし・選択順）。
    ///
    /// キーの導出は表示側（`TagDecorator`）と共通の
    /// [`item_identity_key`](crate::application::navigator::item_identity_key)。覚えられない
    /// 場所（セクション見出しの配下など）の項目は落ちる。
    ///
    /// **1 回のメニュー構築につき 1 回だけ呼ぶこと。** 選択項目ごとにキーを組み直すので、
    /// タグの件数ぶん呼び直すと選択数 × タグ数の導出になる（大きなフォルダーで全選択して
    /// 右クリックすると体感で止まる）。
    ///
    /// キーだけでなく証人と項目そのものを持つのは、自動付与ルール（#1455）が場所の限定を
    /// 祖先の証人で、種別・更新日時を項目で判定するため。キーだけではルールが配るタグを
    /// 引けない。
    pub fn selected_targets(state: &WindowState) -> Vec<TagTarget> {
        let idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[idx];
        Self::targets_from_items(
            pane.get_current_path(),
            pane.get_selected_file_items_with_metadata(),
        )
    }

    /// 項目列（`current` を表示中のもの）から付け外しの対象を作る（重複なし・並びは保つ）。
    /// [`selected_targets`](Self::selected_targets) と詳細タブ（[`details_targets`](Self::details_targets)）が
    /// 同じ導出を通るための 1 か所。
    fn targets_from_items(
        current: &VirtualPath,
        items: Vec<(FileItem, MetadataKey)>,
    ) -> Vec<TagTarget> {
        let mut targets: Vec<TagTarget> = Vec::new();
        for (item, metadata) in items {
            if let Some(key) = item_identity_key(current, &item)
                && !targets.iter().any(|t| t.key == key)
            {
                let scope = scope_witness(current, &item);
                targets.push(TagTarget {
                    key,
                    scope,
                    item,
                    metadata,
                });
            }
        }
        targets
    }

    /// 項目 1 件の付け外しの対象（キー・証人の導出は [`selected_targets`](Self::selected_targets) と同じ）。
    /// `..` と、覚えられない場所の項目は `None`。
    ///
    /// `metadata` は一覧モデルの走査済みの値（#2578。取れなければ `Unscanned`）。
    pub fn target_for_item(
        current: &VirtualPath,
        item: &FileItem,
        metadata: MetadataKey,
    ) -> Option<TagTarget> {
        if item.file_type == crate::domain::FileType::ParentDir {
            return None;
        }
        Self::targets_from_items(current, vec![(item.clone(), metadata)])
            .into_iter()
            .next()
    }

    /// 詳細タブ（#1507）がタグを出す・操作する対象。詳細タブが出している対象と同じ——マーク 2 件以上は
    /// そのマーク全部、それ以外はカーソル行（`..` 除外）。何も無い（現在のフォルダーを出している）・
    /// タグ機能が使えない・ごみ箱の中なら空。
    ///
    /// **マークが 1 件でカーソルが別の行にあるとき、およびマーク 2 件以上のままプレビュー送りの
    /// 着地行にカーソルが居るときは空**にする。詳細はカーソル行を出すが、
    /// 「＋」のポップアップが対象にする [`selected_targets`](Self::selected_targets) はマークの行で、
    /// 出している行と操作される行が食い違うため。
    pub fn details_targets(state: &WindowState, pane_index: usize) -> Vec<TagTarget> {
        if !state.ui.tags.is_active() {
            return Vec::new();
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return Vec::new();
        };
        let current = pane.get_current_path();
        if current.is_recycle_bin() {
            return Vec::new();
        }
        // 送りの着地行（#2430）にカーソルが居るあいだ、詳細はマークが残っていても着地行を出す。
        // そこでマークの共通タグを出すと、表示している行と「×」「＋」が操作する行（マーク）が
        // 食い違う（PR#2610 レビュー P2）——マーク 1 件＋カーソル別行と同じく出さない。
        let on_advanced_row = super::PreviewController::on_advanced_row(state, pane_index);
        let marked = pane.get_marked_file_items_with_metadata();
        if marked.len() >= 2 {
            if on_advanced_row {
                return Vec::new();
            }
            return Self::targets_from_items(current, marked);
        }
        let Some(lv) = pane.active_tab().list_view.as_ref() else {
            return Vec::new();
        };
        let Some(target) = lv
            .get_focused_item_index()
            .and_then(|index| {
                let index = index as usize;
                lv.item_at(index).map(|item| {
                    let metadata = lv.metadata_at(index).unwrap_or(MetadataKey::Unscanned);
                    (item, metadata)
                })
            })
            .and_then(|(item, metadata)| Self::target_for_item(current, &item, metadata))
        else {
            return Vec::new();
        };
        match marked.first() {
            Some(mark)
                if item_identity_key(current, &mark.0).as_deref() != Some(target.key.as_str()) =>
            {
                Vec::new()
            }
            _ => vec![target],
        }
    }

    /// 詳細タブに並べるタグと、各タグの「×」を出すか（#1507）。
    ///
    /// 単一は付いているタグ全部（手動＋ルール）、複数は**全対象に付いているタグだけ**（共通タグ）。
    /// 「×」は [`menu_state`](Self::menu_state) と同じ判定——チェック済みかつ押せるときだけ。
    /// ルール由来のみのタグに出すと、押しても見た目が変わらず手動付与だけが消える（#1455）。
    pub fn details_tags(state: &WindowState, targets: &[TagTarget]) -> Vec<(Tag, bool)> {
        let Some(store) = state.ui.tags.store() else {
            return Vec::new();
        };
        let Some((first, rest)) = targets.split_first() else {
            return Vec::new();
        };
        let mut common =
            store.tags_for_item(&first.key, first.scope.as_deref(), &first.item, &|| {
                first.metadata.value().cloned()
            });
        for target in rest {
            if common.is_empty() {
                break;
            }
            let ids: Vec<TagId> = store
                .tags_for_item(&target.key, target.scope.as_deref(), &target.item, &|| {
                    target.metadata.value().cloned()
                })
                .into_iter()
                .map(|t| t.id)
                .collect();
            common.retain(|t| ids.contains(&t.id));
        }
        common
            .into_iter()
            .map(|tag| {
                let menu = menu_state_for(store.as_ref(), targets, &tag.id);
                let removable = menu.checked && menu.enabled;
                (tag, removable)
            })
            .collect()
    }

    /// 詳細タブのチップの「×」。詳細タブの対象（[`details_targets`](Self::details_targets)）の
    /// **全部**から、そのタグの手動付与を外す。履歴には積まない（トグルと同じ。付け直せる）。
    ///
    /// 押せるのは「外すと見た目が変わる」タグだけ（[`details_tags`](Self::details_tags)）だが、
    /// 押した後に状態が動いている（別の経路で付け外しされた）かもしれないので、付いていない対象は
    /// `unassign` が `false` を返して何も起きない。
    pub fn handle_unassign_tag(state: &mut WindowState, tag: &TagId) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let idx = state.ui.pane_manager.active_pane_index();
        let mut changed = false;
        for TagTarget { key, .. } in Self::details_targets(state, idx) {
            changed |= store.unassign(&key, tag);
        }
        if changed {
            Self::persist_and_refresh(state);
        }
    }

    /// 詳細タブのチップ本体: そのタグの集約（`tag://{id}`）へアクティブペインを移動する。
    /// ツリーの「タグ」節・パンくずと同じ [`NavigationController::navigate_to_path`]（ロック中の
    /// タブは新規タブへ迂回する）。
    ///
    /// [`NavigationController::navigate_to_path`]: super::NavigationController::navigate_to_path
    pub fn open_tag(state: &mut WindowState, window: HWND, tag: &TagId) {
        let idx = state.ui.pane_manager.active_pane_index();
        super::NavigationController::navigate_to_path(
            state,
            window,
            idx,
            VirtualPath::TagQuery {
                id: tag.as_str().to_string(),
            },
            None,
        );
    }

    /// メニューに並べるタグ 1 件の見え方（#1455）。
    ///
    /// - **チェック**は「見えている状態」——選択の全部にそのタグが付いているか。手動付与か
    ///   ルール由来かは問わない。バッジが出ているのにメニューが空欄では、見えているものと
    ///   メニューが食い違う。
    /// - **可否**は「押したら**見えているものが変わるか**」。
    ///
    /// 押した結果は 2 通りしかない（[`handle_toggle_tag`](Self::handle_toggle_tag)）。全部に
    /// 付いていれば手動付与を外し、そうでなければ全部に付ける。後者は「付いていない対象が
    /// ある」が前提なので必ず変わる。前者で変わるのは**手動で付いていて、かつルールが
    /// 配っていない**対象があるときだけ——ルールも配っている対象は、手動付与を落としても
    /// バッジが残る。
    ///
    /// だから手動付与とルールが**重なっている**対象しか無いときも押せない。そこで押せると、
    /// 見た目が何も変わらないまま手動付与だけが消え、以後そのタグは「ルール由来のみ」に
    /// なってメニューから戻せなくなる（横断集約ビューからも黙って外れる）。重複した手動付与を
    /// 落としたいときは「すべてのタグを外す」を使う——あちらは手動付与だけを見て可否を決める。
    ///
    /// `targets` が空なら「チェックなし・押せない」。空をチェック済みにすると、何も選んで
    /// いないのに全項目付与済みに見える。
    pub fn menu_state(state: &WindowState, targets: &[TagTarget], tag: &TagId) -> TagMenuState {
        let Some(store) = state.ui.tags.store() else {
            return TagMenuState::default();
        };
        menu_state_for(store.as_ref(), targets, tag)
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
        let targets = Self::selected_targets(state);
        if targets.is_empty() {
            return;
        }
        // 外す側へ倒すかは**メニューのチェックと同じ判定**（ルール由来を含む実効の付与）で
        // 決める。手動付与だけで決めると、ルールで付いて見えているタグにチェックが立って
        // いるのに、押すと「付ける側」へ倒れて何も変わらない（#1455）。
        let remove = targets.iter().all(|t| {
            store
                .tags_for_item(&t.key, t.scope.as_deref(), &t.item, &|| {
                    t.metadata.value().cloned()
                })
                .iter()
                .any(|x| x.id == tag.id)
        });
        let mut changed = false;
        for TagTarget { key, .. } in &targets {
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

    /// ドラッグ元（フォーカス中の選択）の**同一性キー**（#1770）。タグノードへのドロップが
    /// 付ける先で、可否カーソルと投入の両方がここを通る。
    ///
    /// **FS 境界形へ落とす前の値から導く。** 転送の項目列（`TransferSource::path`）は境界パス
    /// なので、そこからは戻せない——ツリーの Google Drive / Box ノードは末尾 ID だけになり、
    /// 横断集約一覧（`tag://{id}` / `pinned://`）の接続型 FS の行は `/home/alice/a.txt` に
    /// なってスキームを失う。境界パスから `identity_key_of` を引くと、前者は `file:///…/abc123`、
    /// 後者は `file:///home/…` という**誰も指さないキー**へ付き、ドロップは受理されるのに
    /// バッジにも集約ビューにも現れない（PR#2068 レビュー P2）。
    ///
    /// - 一覧: 右クリックの「タグ」と同じ [`selected_targets`](Self::selected_targets)
    ///   （`item_identity_key`）。合成一覧の行は `item.path` 自身が正規 URL なのでそのまま通る。
    /// - ツリー: ノードの `item_map` の `VirtualPath` から
    ///   [`location_identity_key`](crate::application::navigator::location_identity_key)
    ///   （#1050 のその場改名と同じ導出。フラット ID のクラウドは末尾 ID の正規形へ落ちる）。
    ///
    /// キーを導けない場所（ごみ箱の中・セクション見出し・合成コンテナ自身）は落ち、空なら
    /// 「付ける先が決まらない」＝カーソルは禁止・落としても何も起きない。
    pub fn drag_source_keys(state: &WindowState) -> Vec<String> {
        if state.ui.layout_state.last_focused_pane == super::FocusedPane::TreeView {
            return super::TreeController::get_tree_selected_vpath(state)
                .and_then(|vp| crate::application::navigator::location_identity_key(&vp))
                .into_iter()
                .collect();
        }
        Self::selected_targets(state)
            .into_iter()
            .map(|t| t.key)
            .collect()
    }

    /// 転送 / 削除の項目列に添える「転送へ渡すパス → 同一性キー」の表（#2069 / #2073）。
    ///
    /// `entries` は `(一覧の行の値＝境界形へ落とす前のパス, 表示名, 転送へ渡す FS, 転送へ渡す
    /// パス)`。キーは 1 つめと 2 つめから、表の鍵は 3 つめ（FS）と 4 つめ（パス）から作る。
    /// キーの導出規則は [`drag_source_keys`](Self::drag_source_keys) と同じ 2 分岐——ツリーは
    /// 選択ノードの `VirtualPath` から `location_identity_key`、一覧は
    /// `identity_key_of(current, name, 行の値)`（`item_identity_key` と同じ）。**転送の項目列
    /// （`TransferSource::path`）から導き直してはいけない**——あちらは FS 境界形で、横断集約一覧の
    /// 接続型 FS の行は `/home/alice/a.txt`、ツリーの Google Drive / Box ノードは末尾 ID だけになり、
    /// `file:///…` という誰も指さないキーへ流れる（#1770 の D&D 付与を直したときに見つけた既存欠陥）。
    ///
    /// タグを使っていない利用者（ストアが無い / 空）には導出コストを掛けず空の表を返す。導けない
    /// 項目（セクション見出しの配下など）は落ちる。
    ///
    /// # 鍵は `(出所 FS, 境界パス)`
    ///
    /// 完了実績（`TransferUndoInfo::item_src_fs` / `deleted_src_fs`）が `items` / `deleted_paths`
    /// と同順・同数で出所 FS を運ぶので、横断集約一覧で**別の接続先の同じ境界パス**
    /// （`sftp://host-a/home/a.txt` と `sftp://host-b/home/a.txt` はどちらも `/home/a.txt`）を
    /// 同時に選んでも、実績の FS で引き分けて区別できる（#2073）。
    pub fn transfer_tag_keys<'a>(
        state: &WindowState,
        entries: impl IntoIterator<
            Item = (
                &'a Path,
                &'a str,
                &'a std::sync::Arc<dyn crate::domain::FileSystem>,
                PathBuf,
            ),
        >,
    ) -> crate::application::tag_follow::TagSourceKeys {
        if !state.ui.tags.store().is_some_and(|s| !s.is_empty()) {
            return Default::default();
        }
        let mut table = crate::application::tag_follow::TagSourceKeys::default();
        for (item_path, name, fs, transfer_path) in entries {
            let Some(key) = Self::selection_item_key(state, name, item_path) else {
                continue;
            };
            table.insert(fs, transfer_path, key);
        }
        table
    }

    /// 選択項目 1 件の同一性キー。ツリーは選択ノードの `VirtualPath`（選択は 1 件なので引数は
    /// 見ない）、一覧はカレントと行の値から。
    fn selection_item_key(state: &WindowState, name: &str, item_path: &Path) -> Option<String> {
        if state.ui.layout_state.last_focused_pane == super::FocusedPane::TreeView {
            return super::TreeController::get_tree_selected_vpath(state)
                .and_then(|vp| crate::application::navigator::location_identity_key(&vp));
        }
        let idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[idx].get_current_path();
        crate::application::navigator::identity_key_of(current, name, item_path)
    }

    /// ツリーのタグノードへ D&D された項目へ、そのタグを付与する（#1770）。
    ///
    /// トグルではなく**付ける一方**。Files の「サイドバーのタグへドロップ」と同じで、
    /// 既に付いている項目へ落としても外れない（落とす操作に「外す」の意図は無い）。外すのは
    /// 右クリックの「タグ」サブメニュー / クイック付与の役目。
    ///
    /// `keys` は呼び出し側（`FileOperationController`）が転送と同じ材料から
    /// `item_identity_key` の規則で導いたもの。定義の無いタグ（ツリーを作り直す前に消えた
    /// ノード）は `assign` が `false` を返すので何も起きない。1 件でも変われば保存して、
    /// バッジと横断集約ビューを追従させる（右クリック付与と同じ後始末）。変わったら `true`。
    pub fn assign_dropped(state: &mut WindowState, tag: &TagId, keys: &[String]) -> bool {
        let Some(store) = state.ui.tags.store().cloned() else {
            return false;
        };
        let mut changed = false;
        for key in keys {
            changed |= store.assign(key, tag);
        }
        if changed {
            Self::persist_and_refresh(state);
        }
        changed
    }

    /// 対象の**どれか 1 つでも手動付与のタグ**が付いているか（「すべてのタグを外す」の可否）。
    ///
    /// [`menu_state`](Self::menu_state) と同じく、対象は呼び出し側が 1 回だけ求めたものを渡す。
    ///
    /// **ルール由来（#1455）は数えない。** 「すべてのタグを外す」が落とせるのは手動付与だけ
    /// なので、ルールでしかタグが付いていない選択で押せるようにすると、押しても何も消えない。
    pub fn any_tagged(state: &WindowState, targets: &[TagTarget]) -> bool {
        let Some(store) = state.ui.tags.store() else {
            return false;
        };
        targets
            .iter()
            .any(|t| !store.assigned_ids(&t.key).is_empty())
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
        unsafe { Self::open_quick_popup_at(window, None) }
    }

    /// [`open_quick_popup`](Self::open_quick_popup) の本体。`anchor` はポップアップの左上の
    /// スクリーン座標で、`None` ならアクティブな一覧の近く（`popup_host::active_list_anchor`）。
    /// 詳細タブの「＋」（#1507）は自分の左下を渡す。対象は常に
    /// [`selected_targets`](Self::selected_targets)（右クリックの「タグ」と同じ）。
    ///
    /// # Safety
    ///
    /// [`open_quick_popup`](Self::open_quick_popup) と同じ。**`&mut WindowState` を握ったまま
    /// 呼ばない**（#1725）——呼び出し側は投函されたメッセージの処理から呼ぶ。
    pub unsafe fn open_quick_popup_at(window: HWND, anchor: Option<(i32, i32)>) {
        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let targets = match Self::targets(state) {
                        Ok(targets) => targets,
                        Err(reason) => {
                            Self::warn(state, reason);
                            return None;
                        }
                    };
                    let anchor =
                        anchor.unwrap_or_else(|| popup_host::active_list_anchor(state, window));
                    let builder = Self::build_quick_menu(state, &targets)?;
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
    /// 並びとチェックの規則は右クリックの「タグ」サブメニュー（`tags_submenu`）と同じ。
    /// 「新しい一時タグにまとめる」（[`add_temporary_item`](Self::add_temporary_item)）と
    /// 「すべてのタグを外す」（[`add_clear_item`](Self::add_clear_item)）は両方が共通に持つ。
    /// タグ項目そのもの（番号付け・溢れの表示を含む）も両方が
    /// [`add_tag_items`](Self::add_tag_items) で積む。違うのは、末尾に「見つからない付与の掃除」
    /// （`IDM_TAGS_SWEEP`）が**無い**ことの 1 点だけ——あちらは走査を伴う手入れ操作なので、
    /// クイック付与のような一発操作の並びには置かない。
    /// **対象は呼び出し側が 1 回だけ求めたものを渡す**（[`selected_targets`](Self::selected_targets)
    /// の doc）。ここで求め直すと、可否判定のぶんと合わせて 1 回開くごとに 2 度導出することになる。
    fn build_quick_menu(
        state: &WindowState,
        targets: &[TagTarget],
    ) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;

        let theme = &state.ui.theme_state.theme;
        let builder = MenuBuilder::new_popup()
            .ok()?
            .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
            .with_style(MenuPopupStyle::from_theme(theme));

        // 0 件でも開く。「タグの管理...」が同じポップアップにあるので、ここから作れる。
        let builder = Self::add_tag_items(builder, state, targets);
        let builder = Self::add_temporary_item(builder.add_separator(), targets);
        let builder = Self::add_clear_item(builder, state, targets);
        Some(
            builder
                .add_item(
                    crate::presentation::components::menu::IDM_TAGS_MANAGE,
                    &crate::fl!("menu-tags-manage"),
                )
                .add_item(
                    crate::presentation::components::menu::IDM_TAGS_RULES,
                    &crate::fl!("menu-tags-rules"),
                ),
        )
    }

    /// タグ項目を帯（`TAG_CMD_FIRST + index`）で積む（#1317 / #1410 / #2251）。
    ///
    /// 右クリックの「タグ」サブメニューとクイック付与ポップアップの**両方**がここを通る。
    /// 並び・チェック・可否・番号付け・溢れの扱いを 2 か所に書くと、片方だけ上限や表示が
    /// ずれる。
    ///
    /// - 0 件なら「タグがありません」を無効項目で出す（空のメニューは理由が分からない）。
    /// - 帯（[`TAG_CMD_CAPACITY`](crate::presentation::components::menu::TAG_CMD_CAPACITY)）に
    ///   載りきらない分は載せず、件数を無効項目で示す（[`band_split`]）。黙って落とすと、
    ///   作ったはずのタグ（とりわけ作成順で末尾に来る一時タグ #1769）がどこにも見当たらない。
    ///
    /// **対象は呼び出し側が 1 回だけ求めたものを渡す**（[`selected_targets`](Self::selected_targets)
    /// の doc）。
    pub fn add_tag_items(
        mut builder: crate::presentation::components::menu_builder::MenuBuilder,
        state: &WindowState,
        targets: &[TagTarget],
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        use crate::presentation::components::menu::TAG_CMD_FIRST;

        let (shown, dropped) = band_split(Self::tags(state));
        if shown.is_empty() {
            return builder.add_disabled_item(0, &crate::fl!("menu-tags-empty"));
        }
        for (index, tag) in shown.iter().enumerate() {
            // チェックと可否はどちらのメニューでも同じ判定を通す（#1455）。
            let shape = Self::menu_state(state, targets, &tag.id);
            let label = crate::infrastructure::tag_aggregate_filesystem::tag_label(tag);
            builder = builder.add_check_item(
                TAG_CMD_FIRST + index,
                &Self::menu_label(index, &label),
                shape.checked,
                shape.enabled,
            );
        }
        if dropped > 0 {
            // 無効項目の id は「何も選ばれなかった」と同じ 0 にする（ユーザーコマンドの
            // ランチャー #867 と同じ作法）。
            builder =
                builder.add_disabled_item(0, &crate::fl!("tags-menu-truncated", count = dropped));
        }
        builder
    }

    /// [`add_temporary_item`](Self::add_temporary_item) の可否判定（#1769）。対象が 1 件も
    /// 無ければ無効——`MenuBuilder` を介さずに単体でテストできるよう、判定だけを切り出す。
    fn temporary_item_enabled(targets: &[TagTarget]) -> bool {
        !targets.is_empty()
    }

    /// 「新しい一時タグにまとめる」を積む（#1769）。対象が 1 件も無ければ無効項目。
    ///
    /// クイック付与ポップアップと右クリックの「タグ」サブメニューの**両方**がここを通る。
    /// 可否の判定を 2 か所に書くと、片方だけ押せる状態が生まれる。
    pub fn add_temporary_item(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        targets: &[TagTarget],
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        use crate::presentation::components::menu::IDM_TAGS_NEW_TEMPORARY;

        let label = crate::fl!("menu-tags-new-temporary");
        if Self::temporary_item_enabled(targets) {
            builder.add_item(IDM_TAGS_NEW_TEMPORARY, &label)
        } else {
            builder.add_disabled_item(IDM_TAGS_NEW_TEMPORARY, &label)
        }
    }

    /// 「すべてのタグを外す」を積む（#1410）。付いているタグが 1 つも無ければ無効項目。
    ///
    /// クイック付与ポップアップと右クリックの「タグ」サブメニューの**両方**がここを通る。
    /// 可否の判定を 2 か所に書くと、片方だけ押せる状態が生まれる。
    pub fn add_clear_item(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        state: &WindowState,
        targets: &[TagTarget],
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        use crate::presentation::components::menu::IDM_TAGS_CLEAR;

        let label = crate::fl!("menu-tags-clear");
        if Self::any_tagged(state, targets) {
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
        let targets = match Self::targets(state) {
            Ok(targets) => targets,
            Err(reason) => {
                Self::warn(state, reason);
                return;
            }
        };
        let mut changed = false;
        for TagTarget { key, .. } in targets {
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

    /// 選択項目を新しい一時タグにまとめる（#1769）。
    ///
    /// 保存は [`persist_and_refresh`](Self::persist_and_refresh) を通すが、`snapshot()` が
    /// 一時タグを除くので `tags.toml` には載らない——それでも通すのは `next_id`（採番
    /// カウンター）の保存と、ツリー/集約ビューを新しいタグへ追従させるため。
    pub fn handle_new_temporary_tag(state: &mut WindowState) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let targets = match Self::targets(state) {
            Ok(targets) => targets,
            Err(reason) => {
                Self::warn(state, reason);
                return;
            }
        };
        let keys: Vec<String> = targets.into_iter().map(|t| t.key).collect();
        let Some(tag) = store.create_temporary(&keys) else {
            return;
        };
        Self::persist_and_refresh(state);
        let name = crate::infrastructure::tag_aggregate_filesystem::tag_label(&tag);
        Self::toast(
            state,
            ToastOptions::info(crate::fl!(
                "toast-tag-temporary-created",
                name = name,
                count = keys.len().to_string()
            )),
        );
    }

    /// 付け外しの対象キー。できないときは理由を返す（#1410）。
    ///
    /// **可否とキーを 1 つの呼び出しで返す**のが肝。可否だけを返す形にすると、呼び出し側が
    /// キーをもう一度求めることになり、1 回開くごとに選択数 × 2 の導出になる
    /// （[`selected_targets`](Self::selected_targets) の doc）。
    ///
    /// **押せる場所（コマンドパレット・`[keybindings]`）からは黙って落とさない。** 右クリックの
    /// サブメニューは条件が揃わなければ**出ない**ので理由が要らないが、キーやパレットからは
    /// いつでも起動でき、何も起きないと「効かないキー」に見える。
    fn targets(state: &WindowState) -> Result<Vec<TagTarget>, TagBlocked> {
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
        let targets = Self::selected_targets(state);
        if targets.is_empty() {
            return Err(TagBlocked::NoTarget);
        }
        Ok(targets)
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

    /// 自動付与ルールの編集ダイアログを要求する（#1455）。
    ///
    /// **ここでは開かず投函する**（#1940 / #1948）。[`Self::handle_manage_tags`] と同じ理由で、
    /// この関数は `&mut WindowState` を握っており、ダイアログのモーダルループはその借用と
    /// 重なる。開くのは [`Self::open_rules`]。タグが無効なら投函しない。
    pub fn handle_tag_rules(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, ModalDialogKind, post_app_message,
        };

        if state.ui.tags.store().is_none() {
            return;
        }
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::TagRules),
        );
    }

    /// 自動付与ルールの編集ダイアログを開く（[`ModalDialogKind::TagRules`] の配送先, #1948）。
    ///
    /// 借用の割り方は [`Self::open_manage`] と同じ 3 区間。ルールの反映はダイアログ側が
    /// [`TagManager::set_rules`](crate::application::tag_manager::TagManager::set_rules) で
    /// 済ませているので、区間 3 が担うのは保存と再描画だけ——付け外しと同じ
    /// [`persist_and_refresh`](Self::persist_and_refresh) を通す。ルールは行の見え方を変える
    /// ので、一覧の再描画まで含めて 1 か所に寄せてある。
    ///
    /// [`ModalDialogKind::TagRules`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TagRules
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_rules(window: HWND) {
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
        let changed = crate::presentation::dialogs::tag_rules_dialog::show(window, &store, h_font);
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
    /// **UI スレッドで取るのはキー一覧と解決口だけで、キー → FS の解決も実体の確認も背景
    /// スレッドで行う**（[`collect_missing_keys`]、#2138）。`exists` は到達できない NAS で 1 件が
    /// 数十秒ブロックしうる（#881 / #1192）が、解決も無傷ではない——`archive://` の解決は
    /// 書庫を開いて中を読み、ネストした書庫では親から内側を一時ファイルへ書き出す。かつては
    /// 「解決は I/O を伴わない」として UI スレッドで `resolve_fs` を回していたが、それは
    /// 書庫キーには当てはまらなかった。掃除を選んだだけでウィンドウが固まっては掃除に
    /// ならない。
    ///
    /// [`TagFollowPlan`]: crate::application::tag_follow::TagFollowPlan
    pub fn handle_sweep_missing(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let keys = store.assigned_keys();
        if keys.is_empty() {
            Self::finish_sweep(state, window, Vec::new());
            return;
        }
        let idx = state.ui.pane_manager.active_pane_index();
        let resolver = state.ui.pane_manager.panes[idx]
            .active_tab()
            .navigator
            .location_resolver();
        let hwnd_val = window.0 as isize;
        std::thread::spawn(move || {
            let missing = collect_missing_keys(keys, resolver.as_ref());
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
        use crate::application::tag_follow::TagKeyChange;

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
        // 確認は**投函して開く**（#1957）。ここは `&mut WindowState` を握った文脈で、
        // `MessageBoxW` も OS の中で投函済みの `AppMessage` を同じスレッドの `wnd_proc` へ
        // 配送する。**走査の結果は投函の時点で確定させて連れていく**——件数がそのまま文言に
        // なるので、閉じた後に引き直すと答えた数と実際に消す数がずれる。
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowModalDialog(
                crate::presentation::windows::main_window::app_message::ModalDialogKind::TagSweepConfirm {
                    changes,
                },
            ),
        );
    }

    /// 掃除を確認し、承認されたら適用する
    /// （[`ModalDialogKind::TagSweepConfirm`] の配送先, #1957）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番（走査・0 件なら知らせて終わり）は
    /// [`Self::finish_sweep`] で済んでいて、ここに残っているのは「尋ねて、答えを実行に
    /// つなぐ」ことだけ。**タグの器（`store`）は閉じた後に取り直す**——モーダル中もタグの
    /// 付け外しは配送されるので、投函の時点の写しへ適用すると間の変更が消える。
    ///
    /// [`ModalDialogKind::TagSweepConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TagSweepConfirm
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn confirm_sweep_and_apply(
        window: HWND,
        changes: Vec<crate::application::tag_follow::TagKeyChange>,
    ) {
        use crate::application::tag_follow;
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. 開く前 --- 借用は取らない（件数は要求に載っている）。
        // --- 2. モーダル中: 借用ゼロ ---
        if !confirm_sweep(window, changes.len()) {
            return;
        }
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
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
        Self::ensure_rule_metadata_scans(state);
        Self::refresh_tag_views(state);
    }

    /// 全ペインの**全タブ**にメタデータの全件走査をかける（#2578）。ルールの編集（ルール
    /// ダイアログの確定も `persist_and_refresh` を通る）でメタデータ条件のルールが現れた／
    /// 消えたとき、走査の需要が変わるので入口（`ensure_metadata_scan`）へ知らせる。需要が
    /// 無ければ入口が飛行中の走査を取り消す。
    ///
    /// 裏のタブも回す。タブの切り替えは再列挙も走査も起こさないので、表示中のタブだけだと、
    /// 切り替えた先のバッジは次の列挙か監視差分まで出ない。
    pub(crate) fn ensure_rule_metadata_scans(state: &mut WindowState) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            for tab_index in 0..state.ui.pane_manager.panes[pane_index].tabs.len() {
                super::MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
            }
        }
    }

    /// タグを**行の集合として**見せている場所を追従させる（#1318 / #1455）。
    ///
    /// 対象は 3 つ——「タグ」見出しとその配下（`tag://` / `tag://{id}`）を開いているペイン、
    /// **`tag:` 条件を持つ検索結果**（`search://…&tag=…`）を開いているペイン、ツリーの
    /// 「タグ」セクションの子。いずれも合成ビューでファイル監視が効かない。
    ///
    /// **検索結果を落とすと行集合が古いまま残る。** `tag:` の一致判定は `SearchFileSystem` の
    /// **列挙時**に行われるので、`invalidate_all_list_views` が描き直しても行は入れ替わらない
    /// ——開いている `tag:要整理` に、新たに一致した項目が現れず、外れた項目が残る。自動付与
    /// ルール（#1455）はこれを一度に多くの行へ起こすので目に見えるが、手での付け外しでも
    /// 同じことが起きる（どちらも同じ [`persist_and_refresh`](Self::persist_and_refresh) を
    /// 通る）。
    fn refresh_tag_views(state: &mut WindowState) {
        let targets: Vec<usize> = (0..state.ui.pane_manager.panes.len())
            .filter(|&i| {
                let current = state.ui.pane_manager.panes[i].get_current_path();
                current.is_tag_query()
                    || crate::presentation::utils::is_tag_root(current)
                    || is_tag_filtered_search(current)
            })
            .collect();
        for i in targets {
            let _ = super::NavigationController::refresh_pane(state, i, None);
        }
        super::TreeController::refresh_tag_section(state);
        // 詳細タブ（#1507）のチップも追従させる。付け外しは全部ここを通る。
        super::PreviewController::refresh_info(state);
    }
}

/// `tag:` 条件を持つ検索結果のロケーションか（#1455）。
///
/// タグ条件を持たない検索（`search://…?q=報告`）は対象外。付け外しで行集合が変わらないので
/// 再列挙は無駄な走査にしかならず、大きな配下を開いていると付け外しのたびに固まる。
fn is_tag_filtered_search(location: &VirtualPath) -> bool {
    matches!(location, VirtualPath::Search { query, .. } if !query.tags.is_empty())
}

/// [`TagController::menu_state`] の判定そのもの。
///
/// `WindowState` を要さない形に切り出してあるのは、ここが**押した結果と見えている状態を
/// 一致させる**規則の本体だから。ウィンドウを組まずに直接検査できる。
fn menu_state_for(store: &TagManager, targets: &[TagTarget], tag: &TagId) -> TagMenuState {
    if targets.is_empty() {
        return TagMenuState::default();
    }
    // 1 件でも付いていなければ「付ける側」で確定するので、そこで打ち切る。右クリックは
    // タグ件数 × 選択数の走査になり、1 万件を全選択して開く経路が実在する
    // （[`TagController::selected_targets`] の doc）。
    let mut removable = false;
    for target in targets {
        let manual = store.assigned_ids(&target.key).contains(tag);
        if manual && removable {
            // 実効では付いており、外して表示が変わる対象はもう見つかっている。ルールを
            // 引き直しても結論は動かない。
            continue;
        }
        let by_rule = store
            .rule_ids_for_item(target.scope.as_deref(), &target.item, &|| {
                target.metadata.value().cloned()
            })
            .contains(tag);
        if !manual && !by_rule {
            return TagMenuState {
                checked: false,
                enabled: true,
            };
        }
        removable |= manual && !by_rule;
    }
    TagMenuState {
        checked: true,
        enabled: removable,
    }
}

/// 付け外し・メニュー表示の対象 1 件。
///
/// キーと項目を組で持つのは、自動付与ルール（#1455）の評価に両方が要るため——場所の限定は
/// キー（正規 URL）で、名前・種別・更新日時は項目で判定する。
#[derive(Clone)]
pub struct TagTarget {
    /// 付与表と同じ同一性キー（正規 URL）。手動付与を引くのはこちら。
    pub key: String,
    /// ルールの「場所」の限定を判定する**祖先の証人**（`scope_witness`）。Google Drive / Box
    /// の同一性キーは祖先を持たない不透明 ID なので、そちらで祖先を辿ると場所を限定した
    /// ルールが全件外れる。階層パスの FS では [`key`](Self::key) と同じ値になる。
    /// 判定材料が無い場所では `None`。
    pub scope: Option<String>,
    /// 行そのもの。
    pub item: FileItem,
    /// 一覧モデルが全件走査で載せたメタデータ（#2578）。メタデータ条件のルールはこの走査済みの
    /// 値で評価する（未走査・値なしは不一致）。バッジ・「タグ」列と食い違わないよう、メニュー・
    /// 詳細タブも同じ値を渡す。
    pub metadata: MetadataKey,
}

/// メニューに並べるタグ 1 件の見え方（[`TagController::menu_state`]）。
///
/// 既定は「チェックなし・押せない」。選択が空・タグ機能が未配線のときの倒し方である。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TagMenuState {
    /// チェックを立てるか（選択の全部にそのタグが付いているか）。
    pub checked: bool,
    /// 押せるか（押したら見えているものが変わるか）。
    pub enabled: bool,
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

/// 掃除の走査本体（背景スレッド, #1319 / #2138）。付与キーのうち**確かに無い**ものを返す。
///
/// キーごとに 3 段で落とす。いずれも「分からない」は残す側に倒す——掃除は取り返しが効かない。
///
/// - 実体を持たない場所（手編集された `tags.toml` の `tag://…` 等）は確かめようがない。
/// - **FS を解決できないキーは対象から外す。** 未ログインのクラウド・未設定の接続先を
///   「無い」と読むとその場所のタグが一斉に消える（集約ビューがそのキーを黙って落とすのと
///   同じ判断, #1318）。
/// - 解決は門番を持たない [`resolve_location_unverified`] で行う。門番つきの
///   `resolve_location`（＝`resolve_fs`）は書庫内の確かに無いキーを `PathNotFound` で返し、
///   それを「解決できない」と読むと**確かに無いキーだけが永遠に掃除されない**（#2138）。
///   実体の有無は [`is_confirmed_missing`] の 1 回で確かめる。
/// - 同じ書庫（`archive_path`）のキーは 1 回の走査の中で書庫 FS を共有する
///   （[`ScopedLocationResolver`]、#2146）。掃除は全タグの付与キーを一度に走査するので、
///   書庫内のファイルにまとめて付けたタグで効く。
///
/// [`resolve_location_unverified`]: LocationFileSystemResolver::resolve_location_unverified
pub(crate) fn collect_missing_keys(
    keys: Vec<String>,
    resolver: &dyn LocationFileSystemResolver,
) -> Vec<String> {
    let mut scope = ScopedLocationResolver::new(resolver);
    keys.into_iter()
        .filter(|key| {
            let vpath = VirtualPath::from_string(key);
            if vpath.is_synthetic_view() {
                return false;
            }
            let Ok(fs) = scope.resolve_unverified(&vpath) else {
                return false;
            };
            is_confirmed_missing(fs.as_ref(), &vpath.fs_boundary_path())
        })
        .collect()
}

/// 掃除の対象にしてよい＝**FS が「確かに無い」と答えた**キーか（#2127）。
///
/// `Err`（読み口の失敗・鍵が要る）は「分からない」であって「無い」ではない。掃除は取り返しが
/// 効かないので、表示中フォルダーの消滅判定（#1310 の `PathPresence`）と同じく在る側に倒す。
/// `bool` の `exists` では、書庫のキーで NAS の瞬断に当たると「実体なし」に数えられていた。
pub(crate) fn is_confirmed_missing(fs: &dyn crate::domain::FileSystem, path: &Path) -> bool {
    matches!(fs.try_exists(path), Ok(false))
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

/// タグ一覧を帯（[`TAG_CMD_CAPACITY`](crate::presentation::components::menu::TAG_CMD_CAPACITY)）
/// に載る分と、載りきらなかった件数に分ける（#2251）。
///
/// 載る分は**先頭から**取る。帯 id は並び順 index なので、受信側
/// （[`TagController::handle_toggle_tag`]）が引き直す [`TagController::tags`] の先頭部分と
/// 一致していなければならない——途中を間引いたり並べ替えたりすると、選んだのと別のタグが付く。
fn band_split(mut tags: Vec<Tag>) -> (Vec<Tag>, usize) {
    use crate::presentation::components::menu::TAG_CMD_CAPACITY;

    let dropped = tags.len().saturating_sub(TAG_CMD_CAPACITY);
    tags.truncate(TAG_CMD_CAPACITY);
    (tags, dropped)
}

#[cfg(test)]
mod tests {
    use super::{
        TagController, TagTarget, band_split, collect_missing_keys, is_confirmed_missing,
        menu_state_for,
    };
    use crate::application::tag_manager::TagManager;
    use crate::application::tag_rule::TagRule;
    use crate::domain::error::AppError;
    use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
    use crate::domain::fs_resolver::LocationFileSystemResolver;
    use crate::domain::tag::{TagColor, TagId, TagStore};
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::components::popup_menu::layout;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    fn target(name: &str) -> TagTarget {
        let path = PathBuf::from(format!(r"C:\work\{name}"));
        let key = VirtualPath::Physical(path.clone()).to_canonical_url();
        TagTarget {
            // 階層パスの FS では証人と同一性キーが同じ値になる。
            scope: Some(key.clone()),
            key,
            item: FileItem::new(name.to_string(), path, FileType::File, 0, None, 0),
            metadata: crate::application::item_model::MetadataKey::Unscanned,
        }
    }

    /// タグを 1 つ持つストア。
    fn store_with_a_tag() -> (TagManager, TagId) {
        let store = TagManager::new();
        let red = store.create("作業中", TagColor::Red).id;
        (store, red)
    }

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

    // ---- 変更後に再列挙する場所（#1455）----

    /// `tag:` 条件を持つ検索は再列挙の対象。`tag:` の一致判定は列挙時に行われるので、
    /// ここを落とすと開いている検索の行集合が古いまま残る（新たに一致した項目が現れず、
    /// 外れた項目が残る）。
    #[test]
    fn a_tag_filtered_search_is_refreshed() {
        let query = crate::domain::virtual_path::SearchQuery {
            tags: vec![vec!["作業中".to_string()]],
            ..Default::default()
        };
        let location = VirtualPath::Search {
            base: Box::new(VirtualPath::from_string(r"C:\work")),
            query: Box::new(query),
        };
        assert!(super::is_tag_filtered_search(&location));
    }

    /// タグ条件を持たない検索は対象外。付け外しで行集合が変わらないので、再列挙は無駄な
    /// 走査にしかならない——大きな配下を開いていると付け外しのたびに固まる。
    #[test]
    fn a_plain_search_is_not_refreshed() {
        let location = VirtualPath::Search {
            base: Box::new(VirtualPath::from_string(r"C:\work")),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("報告")),
        };
        assert!(!super::is_tag_filtered_search(&location));
    }

    /// 普通のフォルダーも対象外（ファイル監視が効く場所まで再列挙しない）。
    #[test]
    fn a_plain_folder_is_not_refreshed() {
        assert!(!super::is_tag_filtered_search(&VirtualPath::from_string(
            r"C:\work"
        )));
    }

    // ---- メニューの見え方と自動付与ルール（#1455）----

    /// 選択が空なら「チェックなし・押せない」。空をチェック済みにすると、何も選んでいないのに
    /// 全項目付与済みに見える。
    #[test]
    fn an_empty_selection_is_unchecked_and_disabled() {
        let (store, red) = store_with_a_tag();
        let shape = menu_state_for(&store, &[], &red);
        assert!(!shape.checked);
        assert!(!shape.enabled);
    }

    /// 手で付けたタグは、これまでどおりチェック付きで**押せる**。
    #[test]
    fn a_manually_assigned_tag_stays_togglable() {
        let (store, red) = store_with_a_tag();
        let t = target("a.txt");
        store.assign(&t.key, &red);

        let shape = menu_state_for(&store, std::slice::from_ref(&t), &red);
        assert!(shape.checked);
        assert!(shape.enabled);
    }

    /// ルールでしか付いていないタグは**チェック付きの無効項目**。押しても外れないものを
    /// 押せるままにすると、「外したのにバッジが消えない」という壊れて見える状態になる。
    #[test]
    fn a_tag_that_only_a_rule_grants_is_checked_but_disabled() {
        let (store, red) = store_with_a_tag();
        store.set_rules(vec![TagRule::new(red.clone(), "*.txt", "", true)]);
        let t = target("a.txt");

        let shape = menu_state_for(&store, std::slice::from_ref(&t), &red);
        assert!(shape.checked, "バッジが出ている状態と一致させる");
        assert!(!shape.enabled);
    }

    /// 一部の項目だけがルール由来なら**押せるまま**。ルールの当たらない項目は手動付与を
    /// 外せるので、押しても何も起きないことにはならない。
    #[test]
    fn a_partly_rule_granted_tag_is_still_togglable() {
        let (store, red) = store_with_a_tag();
        store.set_rules(vec![TagRule::new(red.clone(), "*.bak", "", true)]);
        let by_rule = target("a.bak");
        let by_hand = target("b.txt");
        store.assign(&by_hand.key, &red);

        let shape = menu_state_for(&store, &[by_rule, by_hand], &red);
        assert!(shape.checked);
        assert!(shape.enabled);
    }

    /// 手動付与とルールが**重なっている**項目も押せない。押せると、見た目が何も変わらない
    /// まま手動付与だけが消え、以後そのタグは「ルール由来のみ」になってメニューから戻せない
    /// （横断集約ビューからも黙って外れる）。
    #[test]
    fn a_tag_granted_both_ways_is_not_togglable() {
        let (store, red) = store_with_a_tag();
        store.set_rules(vec![TagRule::new(red.clone(), "*.txt", "", true)]);
        let t = target("a.txt");
        store.assign(&t.key, &red);

        let shape = menu_state_for(&store, std::slice::from_ref(&t), &red);
        assert!(shape.checked, "バッジが出ている状態と一致させる");
        assert!(!shape.enabled);
        // 手動付与そのものは残る（「すべてのタグを外す」で落とせる逃げ道）。
        assert!(store.assigned_ids(&t.key).contains(&red));
    }

    /// ルールが配っていない項目が 1 つでも手動で付いていれば押せる（その項目の表示は変わる）。
    #[test]
    fn a_manual_assignment_outside_the_rule_keeps_the_item_togglable() {
        let (store, red) = store_with_a_tag();
        store.set_rules(vec![TagRule::new(red.clone(), "*.bak", "", true)]);
        let overlapped = target("a.bak");
        let manual_only = target("b.txt");
        store.assign(&overlapped.key, &red);
        store.assign(&manual_only.key, &red);

        let shape = menu_state_for(&store, &[overlapped, manual_only], &red);
        assert!(shape.checked);
        assert!(shape.enabled);
    }

    /// 一部にしか付いていないタグはチェックが立たない（トグルは付ける側へ倒れる, #1317）。
    /// ルールを足してもこの規則は変わらない。
    #[test]
    fn a_tag_on_only_some_of_the_selection_is_unchecked() {
        let (store, red) = store_with_a_tag();
        let tagged = target("a.txt");
        let untagged = target("b.txt");
        store.assign(&tagged.key, &red);

        let shape = menu_state_for(&store, &[tagged, untagged], &red);
        assert!(!shape.checked);
        assert!(shape.enabled);
    }

    /// **掃除は「確かに無い」だけを数え、「分からない」は残す**（#2127）。
    /// `try_exists` を `exists` に戻す変異（`Err` が `false`＝無いに畳まれる）で落ちる。
    /// `try_exists` の答えだけを差し替えられる最小の FS（掃除の判定用）。
    struct ProbeFs(fn() -> Result<bool, AppError>);
    impl FileSystem for ProbeFs {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, path: &Path) -> bool {
            self.try_exists(path).unwrap_or(false)
        }
        fn try_exists(&self, _: &Path) -> Result<bool, AppError> {
            (self.0)()
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    #[test]
    fn sweep_keeps_keys_whose_existence_is_unknown() {
        let path = Path::new("sub/a.txt");
        assert!(
            !is_confirmed_missing(
                &ProbeFs(|| Err(AppError::Io(std::io::Error::from_raw_os_error(59)))),
                path
            ),
            "読み口の失敗を「無い」に数えてはならない"
        );
        assert!(
            !is_confirmed_missing(
                &ProbeFs(|| Err(AppError::ArchivePasswordRequired("a.7z".into()))),
                path
            ),
            "鍵が要るだけの書庫の中身を「無い」に数えてはならない"
        );
        assert!(!is_confirmed_missing(&ProbeFs(|| Ok(true)), path));
        assert!(
            is_confirmed_missing(&ProbeFs(|| Ok(false)), path),
            "確かに無いキーは掃除の対象"
        );
    }

    /// 書庫内の内部パスごとに答えを固定した FS（掃除の走査用、#2146）。
    ///
    /// `ScopedLocationResolver` が同じ書庫のキーへ同じ FS を返すため、`try_exists` は
    /// 呼び出し時の内部パスで答えを選ぶ必要がある（`ProbeFs` はパスを無視する 1 答え固定
    /// なので、同じ書庫の 2 キーで使い分けられない）。一致しないパスは `panic!`。
    type PathProbeAnswer = fn() -> Result<bool, AppError>;
    struct PathProbeFs(Vec<(PathBuf, PathProbeAnswer)>);
    impl FileSystem for PathProbeFs {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, path: &Path) -> bool {
            self.try_exists(path).unwrap_or(false)
        }
        fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
            match self.0.iter().find(|(p, _)| p == path) {
                Some((_, answer)) => answer(),
                None => panic!("答えを持たない内部パスが解決された: {}", path.display()),
            }
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    /// 付与キーごとの答えを固定した解決口（掃除の走査用）。
    ///
    /// **`resolve_location` は門番の代役として常に `PathNotFound` を返す**——本物の
    /// `ArchiveSchemeProvider::resolve` が「確かに無い」書庫内キーに返すのと同じ形。走査が
    /// こちらを呼ぶと、確かに無いキーが「解決できない」に化けて掃除から漏れる（#2138）。
    /// 呼ばれた事実は `verified_calls` に残す。
    type SweepAnswer = Result<Arc<dyn FileSystem>, AppError>;

    #[derive(Default)]
    struct SweepResolver {
        by_key: Vec<(String, SweepAnswer)>,
        verified_calls: Mutex<Vec<String>>,
        unverified_calls: Mutex<Vec<String>>,
    }

    impl SweepResolver {
        fn with(mut self, key: &str, answer: SweepAnswer) -> Self {
            self.by_key.push((key.to_string(), answer));
            self
        }
        fn answer_for(&self, location: &VirtualPath) -> SweepAnswer {
            let url = location.to_canonical_url();
            match self.by_key.iter().find(|(key, _)| *key == url) {
                Some((_, Ok(fs))) => Ok(fs.clone()),
                Some((_, Err(AppError::CredentialsNotConfigured(m)))) => {
                    Err(AppError::CredentialsNotConfigured(m.clone()))
                }
                Some((_, Err(other))) => panic!("未対応の答え: {other:?}"),
                None => panic!("答えを持たないキーが解決された: {url}"),
            }
        }
    }

    impl LocationFileSystemResolver for SweepResolver {
        fn resolve_location(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            self.verified_calls
                .lock()
                .unwrap()
                .push(location.to_canonical_url());
            Err(AppError::PathNotFound(location.to_canonical_url()))
        }
        fn resolve_location_unverified(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            self.unverified_calls
                .lock()
                .unwrap()
                .push(location.to_canonical_url());
            self.answer_for(location)
        }
    }

    fn probe(answer: fn() -> Result<bool, AppError>) -> SweepAnswer {
        Ok(Arc::new(ProbeFs(answer)))
    }

    /// **書庫内の確かに無いキーは掃除の対象に入り、それ以外は残る**（#2138）。
    ///
    /// 走査を門番つきの `resolve_location`（＝旧 `resolve_fs`）へ戻す変異で落ちる——
    /// `gone.txt` が `PathNotFound` → 「解決できない」に化けて結果から消える。
    /// 「読み口の失敗」「鍵が要る」「解決できない」「合成ビュー」を残す側は、それぞれの
    /// 分岐を `true` に倒す変異で落ちる。
    ///
    /// 同じ書庫の 2 キー（`GONE` / `PRESENT`、共に `a.zip`）が 1 回の解決になる（#2146）。
    /// 掃除が `ScopedLocationResolver` を通らない変異で 5 回になり落ちる。
    #[test]
    fn sweep_counts_confirmed_missing_archive_entry_and_keeps_the_rest() {
        const GONE: &str = "archive:///C:/x/a.zip!/gone.txt";
        const PRESENT: &str = "archive:///C:/x/a.zip!/x.txt";
        const UNREADABLE: &str = "archive:///L:/nas/b.zip!/y.txt";
        const LOCKED: &str = "archive:///C:/x/c.7z!/z.txt";
        const NOT_LOGGED_IN: &str = "gdrive://abc";
        const SYNTHETIC: &str = "tag://t1";

        // a.zip は内部パスごとに答える 1 つの FS を共有する（GONE と PRESENT の両方に登録）。
        // ScopedLocationResolver が書庫 FS を共有するので、2 つ目のキーでは resolver
        // ではなく既に返した FS の try_exists が引かれる。
        let a_zip_fs: Arc<dyn FileSystem> = Arc::new(PathProbeFs(vec![
            (PathBuf::from("gone.txt"), || Ok(false)),
            (PathBuf::from("x.txt"), || Ok(true)),
        ]));
        let resolver = SweepResolver::default()
            .with(GONE, Ok(a_zip_fs.clone()))
            .with(PRESENT, Ok(a_zip_fs))
            .with(
                UNREADABLE,
                probe(|| Err(AppError::Io(std::io::Error::from_raw_os_error(59)))),
            )
            .with(
                LOCKED,
                probe(|| Err(AppError::ArchivePasswordRequired("c.7z".into()))),
            )
            .with(
                NOT_LOGGED_IN,
                Err(AppError::CredentialsNotConfigured("gdrive".into())),
            );
        let keys: Vec<String> = [GONE, PRESENT, UNREADABLE, LOCKED, NOT_LOGGED_IN, SYNTHETIC]
            .iter()
            .map(|k| k.to_string())
            .collect();

        let missing = collect_missing_keys(keys, &resolver);

        assert_eq!(
            missing,
            vec![GONE.to_string()],
            "確かに無いキーだけが掃除の対象"
        );
        assert!(
            resolver.verified_calls.lock().unwrap().is_empty(),
            "走査は門番つきの resolve_location を通ってはならない: {:?}",
            resolver.verified_calls.lock().unwrap()
        );
        let unverified = resolver.unverified_calls.lock().unwrap();
        assert!(
            !unverified.iter().any(|k| k == SYNTHETIC),
            "合成ビューのキーは解決しない: {unverified:?}"
        );
        assert_eq!(
            unverified.len(),
            4,
            "同じ書庫の 2 キーは 1 回だけ解決し、他の 3 キーはそれぞれ 1 回"
        );
    }

    /// 「新しい一時タグにまとめる」の可否は対象の空/非空だけで決まる（#1769）。
    #[test]
    fn new_temporary_item_is_disabled_without_targets() {
        assert!(!TagController::temporary_item_enabled(&[]));
        assert!(TagController::temporary_item_enabled(&[target("a")]));
    }

    /// `handle_new_temporary_tag` は `persist_and_refresh` を通すので、`next_id`（採番
    /// カウンター）は保存されるが、一時タグ自身は `snapshot()` が除くので `tags.toml` に
    /// 載らない（#1769）。
    ///
    /// 消して走らせたら (b) が落ちることを確かめてから戻した
    /// （`Self::persist_and_refresh(state);` を消し、テストは red → 元へ戻す）。
    #[test]
    fn new_temporary_tag_saves_the_id_counter_but_not_the_tag() {
        use crate::domain::config::AppConfig;
        use crate::domain::file_system::FileType;
        use crate::infrastructure::tag_repository::TagRepository;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockListView;

        let fs = crate::tests::mocks::MockFileSystem::new(Vec::new());
        let mut state = create_test_state_with_fs(Arc::new(fs));

        let store = Arc::new(TagManager::new());
        state.ui.tags = TagState::new(store.clone());
        state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );

        let dir = tempfile::tempdir().expect("一時ディレクトリを作れるはず");
        let repo = Arc::new(TagRepository::new(dir.path().join("tags.toml")));
        state.services.tag_repository = Some(repo.clone());

        // アクティブペインの一覧に 1 件だけ置いて選択する。
        let item = FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\a.txt"),
            FileType::File,
            0,
            None,
            0,
        );
        let lv = MockListView::new();
        *lv.model_items.lock().unwrap() = vec![item];
        *lv.item_count.lock().unwrap() = 1;
        lv.checked_indices.lock().unwrap().push(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        TagController::handle_new_temporary_tag(&mut state);

        let (loaded, failure) = repo.load();
        assert!(
            failure.is_none(),
            "保存した tags.toml が読めない: {failure:?}"
        );
        assert!(
            loaded.tags.is_empty(),
            "一時タグは tags.toml に載らない: {:?}",
            loaded.tags
        );
        // 作った一時タグの番号（`t{n}`）を越えていること。越えていなければ、次回起動で
        // 作った通常タグが同じ番号を再利用する。
        let temp_number: u32 = store.tags()[0]
            .id
            .as_str()
            .trim_start_matches('t')
            .parse()
            .expect("一時タグは t{n} の形で採番される");
        assert!(
            loaded.next_id > temp_number,
            "next_id（採番カウンター）は一時タグの番号を越えて保存される: {} <= {temp_number}",
            loaded.next_id
        );
    }

    /// `n` 件のタグ（作成順）。
    fn tags_of(n: usize) -> Vec<crate::domain::tag::Tag> {
        let store = TagManager::new();
        for i in 0..n {
            store.create(&format!("tag{i}"), TagColor::Red);
        }
        store.tags()
    }

    /// 旧来の 64 枠を超えた 65 件目も帯に載ること（#2251）。
    ///
    /// 64 枠のままだと 65 件目——作ったばかりの一時タグ（#1769）は作成順で必ずここに来る——が
    /// 右クリックの「タグ」からもクイック付与からも付け外しできない。
    #[test]
    fn band_split_keeps_65th_tag() {
        let tags = tags_of(65);
        let last = tags.last().map(|t| t.id.clone());
        let (shown, dropped) = band_split(tags);
        assert_eq!(shown.len(), 65);
        assert_eq!(dropped, 0);
        assert_eq!(shown.last().map(|t| t.id.clone()), last);
    }

    /// 帯に載りきらない分は**先頭から**載せ、溢れた件数を返すこと（#2251）。
    ///
    /// 帯 id は並び順 index なので、載せる分は受信側が引き直す一覧の先頭部分と一致して
    /// いなければならない。末尾の載った項目は帯の末尾 id に当たる。
    #[test]
    fn band_split_reports_overflow_beyond_capacity() {
        use crate::presentation::components::menu::{
            TAG_CMD_CAPACITY, TAG_CMD_FIRST, TAG_CMD_LAST,
        };

        let tags = tags_of(TAG_CMD_CAPACITY + 3);
        let head: Vec<TagId> = tags[..TAG_CMD_CAPACITY]
            .iter()
            .map(|t| t.id.clone())
            .collect();
        let (shown, dropped) = band_split(tags);
        assert_eq!(dropped, 3);
        assert_eq!(
            shown.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
            head,
            "載せる分は一覧の先頭部分そのもの"
        );
        assert_eq!(TAG_CMD_FIRST + shown.len() - 1, TAG_CMD_LAST);
    }
}
