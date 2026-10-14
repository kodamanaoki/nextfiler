//! カスケード宛先メニュー（#1359）。登録フォルダーの配下を階層ポップアップでたどり、選んだ
//! フォルダーへ選択項目をコピー / 移動する（`copy-to-folder-menu` / `move-to-folder-menu`、
//! 登録フォルダーダイアログの［階層から選ぶ…］）。
//!
//! # 形
//!
//! - ルートに登録フォルダーを並べる。`cascade = true` のものは遅延サブメニュー
//!   （[`PopupItemKind::LazySubmenu`]）、それ以外はその場で確定するコマンド項目。
//! - サブメニューの先頭は常に「このフォルダーへ」。その下に子フォルダーを遅延サブメニューとして
//!   並べる（子を持つかは開くまで分からないので、全部を矢印付きにする——As/R の DIRECTORY と同じ）。
//!
//! # 子フォルダーの列挙は主窓が持つ
//!
//! 列挙は遅い FS（NAS・クラウド）で数十秒かかりうるので、モーダルループの中で待てない（#1087）。
//! パンくずのフライアウト（#825）・ダイアログのパス補完（#2317）と同じく `TreeExpansionJob` に
//! 投げ、完了は `AppMessage::TreeExpandComplete` で主窓へ届く。往復は次のとおり:
//!
//! 1. サブメニューを開く → セッションが [`CascadeInbox::request`] を呼ぶ → 主窓へ
//!    [`AppMessage::CascadeDestListing`] を投函（ポップアップのモーダルループが主窓へ配る）。
//! 2. 主窓（[`CascadeDestController::on_listing_request`]）が FS を解決して列挙を投入し、
//!    ジョブ id を控え（[`CascadeDestSlot`]）に積む。
//! 3. 完了（[`CascadeDestController::on_ready`]）で控えと照合し、結果を共有の受け箱
//!    （[`CascadeInbox`]）へ入れて、ポップアップのルートへ
//!    [`WM_POPUP_LAZY_READY`] を投函する。セッションはその階層を開き直す。
//!
//! 受け箱は `Rc` で主窓の控えとポップアップの両方が持つ。どちらも UI スレッドで、主窓側の
//! 処理はポップアップのモーダルループが配ったメッセージの中で走る（借用は区間 2 で 0）。
//!
//! # 宛先 id
//!
//! 項目は開いた分だけ後から増えるので、表示順 index では id を振れない。受け箱が項目を作る
//! たびに [`menu::CASCADE_DEST_CMD_FIRST`] から順に払い出し、宛先パスと組にする。閉じた直後に
//! その場で引き戻す（`WM_COMMAND` へは流さない）。
//!
//! [`AppMessage::CascadeDestListing`]: crate::presentation::windows::main_window::app_message::AppMessage::CascadeDestListing

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, PostMessageW};

use super::popup_host::{self, PopupRequest};
use super::{DirectoryListingController, FileOperationController, WindowState};
use crate::application::job_manager::{ExpansionTarget, JobId};
use crate::application::tag_follow::TagSourceKeys;
use crate::domain::FileItem;
use crate::domain::config::RegisteredFolder;
use crate::domain::error::AppError;
use crate::domain::file_system::TransferSource;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::breadcrumb::{FLYOUT_ITEM_LIMIT, FlyoutChildren, flyout_children};
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, numbered_label};
use crate::presentation::components::popup_menu::window::WM_POPUP_LAZY_READY;
use crate::presentation::components::popup_menu::{
    LazySubmenuSource, MenuPopupStyle, PopupItem, PopupItemKind,
};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// 開くときに持ち込む転送の中身（`ModalDialogKind::TransferCascadeMenu` の載せ物）。
pub struct CascadeTransfer {
    pub is_move: bool,
    /// 宛先 FS を解決するペイン。
    pub active_index: usize,
    /// 項目ごとの出所（投函側で確定済み, #2079）。
    pub sources: Vec<TransferSource>,
    /// 転送追従の出所キー表（#2069）。
    pub tag_keys: TagSourceKeys,
}

/// [`UIComponents::cascade_dest`](super::ui_components::UIComponents::cascade_dest) の控え。
/// メニューを出している間だけ生きる。
pub struct CascadeDestSlot {
    /// ポップアップと共有する受け箱。
    pub inbox: Rc<CascadeInbox>,
    /// 子フォルダーの FS を解決するペイン（開いたときのアクティブペイン）。
    pub active_index: usize,
    /// 投入中の列挙（ジョブ id, ノード key）。複数のサブメニューを続けて開けるので複数本。
    pub pending: Vec<(JobId, usize)>,
}

/// フォルダー 1 つぶん（ルートの登録フォルダー・列挙で見つかった子）。key は `nodes` の index。
struct Node {
    path: VirtualPath,
    /// 「このフォルダーへ」の宛先 id。開いたときに払い出す（開かない子の分で帯を使わない）。
    here: HereId,
    listing: Listing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HereId {
    Unassigned,
    Assigned(usize),
    /// 帯を使い切った。項目は選べない形で出す。
    Exhausted,
}

enum Listing {
    NotRequested,
    Loading,
    /// 子のノード key と表示名、上限で載せなかった件数。
    Ready {
        children: Vec<(usize, String)>,
        dropped: usize,
    },
    Failed,
}

#[derive(Default)]
struct Inner {
    nodes: Vec<Node>,
    /// 宛先 id の払い出し表。`CASCADE_DEST_CMD_FIRST + index` が id。
    dests: Vec<VirtualPath>,
    /// 揃ったことを知らせる先（ポップアップのルート）。最初の要求で知る。
    notify: Option<HWND>,
}

impl Inner {
    fn alloc_dest(&mut self, path: VirtualPath) -> Option<usize> {
        if self.dests.len() >= menu::CASCADE_DEST_CMD_CAPACITY {
            return None;
        }
        self.dests.push(path);
        Some(menu::CASCADE_DEST_CMD_FIRST + self.dests.len() - 1)
    }

    fn add_node(&mut self, path: VirtualPath, here: HereId) -> usize {
        self.nodes.push(Node {
            path,
            here,
            listing: Listing::NotRequested,
        });
        self.nodes.len() - 1
    }

    fn dest_for(&self, cmd: usize) -> Option<VirtualPath> {
        self.dests.get(menu::cascade_dest_cmd_index(cmd)?).cloned()
    }

    /// `key` のサブメニューのいまの中身。「このフォルダーへ」の id はここで払い出す。
    fn level_items(&mut self, key: usize) -> Vec<PopupItem> {
        let Some(node) = self.nodes.get(key) else {
            return Vec::new();
        };
        let here = match node.here {
            HereId::Unassigned => {
                let path = node.path.clone();
                let here = self
                    .alloc_dest(path)
                    .map_or(HereId::Exhausted, HereId::Assigned);
                self.nodes[key].here = here;
                here
            }
            here => here,
        };

        let mut items = vec![match here {
            HereId::Assigned(id) => command(&crate::fl!("cascade-dest-here"), id),
            _ => disabled(&crate::fl!("cascade-dest-here")),
        }];
        items.push(separator());
        match &self.nodes[key].listing {
            Listing::NotRequested | Listing::Loading => {
                items.push(disabled(&crate::fl!("cascade-dest-loading")));
            }
            Listing::Failed => items.push(disabled(&crate::fl!("cascade-dest-error"))),
            Listing::Ready { children, dropped } => {
                if children.is_empty() && *dropped == 0 {
                    items.push(disabled(&crate::fl!("breadcrumb-flyout-empty")));
                }
                for (child, label) in children {
                    items.push(PopupItem {
                        label: escape_mnemonic(label),
                        glyph: None,
                        enabled: true,
                        checked: false,
                        kind: PopupItemKind::LazySubmenu { key: *child },
                    });
                }
                let count = *dropped;
                if count > 0 {
                    items.push(separator());
                    items.push(disabled(&crate::fl!(
                        "breadcrumb-flyout-truncated",
                        count = count
                    )));
                }
            }
        }
        items
    }

    /// 列挙の結果を入れる。`Ok` の子はノードとして登録する。
    fn store(&mut self, key: usize, result: Result<FlyoutChildren, ()>) {
        let listing = match result {
            Ok(found) => {
                let children = found
                    .entries
                    .into_iter()
                    .map(|entry| {
                        let child = self.add_node(entry.target, HereId::Unassigned);
                        (child, entry.label)
                    })
                    .collect();
                Listing::Ready {
                    children,
                    dropped: found.dropped,
                }
            }
            Err(()) => Listing::Failed,
        };
        if let Some(node) = self.nodes.get_mut(key) {
            node.listing = listing;
        }
    }
}

/// ポップアップと主窓の控えが共有する受け箱（UI スレッド専用）。
pub struct CascadeInbox {
    /// 列挙の要求を投函する先（メインウィンドウ）。
    main: HWND,
    inner: RefCell<Inner>,
}

impl CascadeInbox {
    pub(super) fn new(main: HWND) -> Self {
        Self {
            main,
            inner: RefCell::new(Inner::default()),
        }
    }

    /// 選ばれた id の宛先。帯の外（0 = 未選択・無効項目）は `None`。
    pub fn dest_for(&self, cmd: usize) -> Option<VirtualPath> {
        self.inner.borrow().dest_for(cmd)
    }

    fn node_path(&self, key: usize) -> Option<VirtualPath> {
        self.inner.borrow().nodes.get(key).map(|n| n.path.clone())
    }

    /// 列挙の結果を入れ、ポップアップへ知らせる。
    fn deliver(&self, key: usize, result: Result<FlyoutChildren, ()>) {
        let notify = {
            let mut inner = self.inner.borrow_mut();
            inner.store(key, result);
            inner.notify
        };
        let Some(notify) = notify else {
            return;
        };
        // 閉じた後に届いた分は控えごと捨てているので通常ここへは来ない。万一の取りこぼしで、
        // 破棄済み（値が再利用された）窓へ私用メッセージを投げないよう確かめる。
        if unsafe { IsWindow(Some(notify)) }.as_bool() {
            unsafe {
                let _ = PostMessageW(Some(notify), WM_POPUP_LAZY_READY, WPARAM(key), LPARAM(0));
            }
        }
    }
}

impl LazySubmenuSource for CascadeInbox {
    fn snapshot(&self, key: usize) -> Vec<PopupItem> {
        self.inner.borrow_mut().level_items(key)
    }

    fn request(&self, key: usize, notify: HWND) {
        let mut inner = self.inner.borrow_mut();
        inner.notify = Some(notify);
        let Some(node) = inner.nodes.get_mut(key) else {
            return;
        };
        // 投げるのは 1 ノード 1 回だけ。開き直し（ホバーで出入り・揃ったときの開き直し）の
        // たびに列挙を投げると、遅い NAS で Concurrent レーンが同じ列挙で埋まる。
        //
        // **失敗（`Failed`）もやり直さない。** 揃ったとき（失敗を含む）にセッションは同じ階層を
        // 開き直して `request` をもう一度呼ぶので、ここで失敗から投げ直すと「失敗 → 開き直し →
        // 投げ直し → 失敗」が止まらない。失敗はそのメニューを閉じるまで残り、開き直せば
        // 改めて読む（仕様: registered_folders.md §3.3）。
        if !matches!(node.listing, Listing::NotRequested) {
            return;
        }
        node.listing = Listing::Loading;
        drop(inner);
        if !post_app_message(self.main, AppMessage::CascadeDestListing { key }) {
            self.inner.borrow_mut().store(key, Err(()));
        }
    }
}

/// 主窓側の受け持ち（列挙の投入と完了の受け取り）。
pub struct CascadeDestController;

impl CascadeDestController {
    /// ポップアップからの列挙要求（[`AppMessage::CascadeDestListing`]）。
    ///
    /// [`AppMessage::CascadeDestListing`]: crate::presentation::windows::main_window::app_message::AppMessage::CascadeDestListing
    pub fn on_listing_request(state: &mut WindowState, key: usize) {
        let Some((inbox, active_index)) = state
            .ui
            .ui_components
            .cascade_dest
            .as_ref()
            .map(|slot| (slot.inbox.clone(), slot.active_index))
        else {
            return;
        };
        let Some(path) = inbox.node_path(key) else {
            return;
        };
        let Some(job_id) = Self::submit_listing(state, active_index, &path) else {
            // 解決できない（未ログインのクラウド・未接続の接続先）・投入できない。メニューの中で
            // ログイン確認やエラーダイアログは出せないので、項目の中で「読み込めない」と見せる。
            inbox.deliver(key, Err(()));
            return;
        };
        // 別のサブメニューへ移っても、投げた列挙は**取り消さない**（パンくずのフライアウトは
        // 前の要求を取り消すが、あちらは一覧を 1 枚出して終わる）。ここでは戻ってきたときに
        // 結果をそのまま使えるほうが、同じ遅い列挙をやり直すより速い。取り消すのはメニューを
        // 閉じたとき（`close`）。
        if let Some(slot) = state.ui.ui_components.cascade_dest.as_mut() {
            slot.pending.push((job_id, key));
        }
    }

    fn submit_listing(
        state: &mut WindowState,
        active_index: usize,
        path: &VirtualPath,
    ) -> Option<JobId> {
        let fs = state
            .ui
            .pane_manager
            .panes
            .get_mut(active_index)?
            .active_tab_mut()
            .navigator
            .resolve_fs(path)
            .inspect_err(|e| log::warn!("カスケード宛先メニュー: FS を解決できない {path:?}: {e}"))
            .ok()?;
        // 隠しフォルダーの扱いは一覧・ツリー・フライアウトと同じ解決（#835 / #1457）。
        let visibility = DirectoryListingController::resolve_visibility(state, path);
        state.services.job_manager.as_ref()?.request_tree_expansion(
            fs,
            path.to_fs_path(),
            ExpansionTarget::CascadeDestMenu,
            visibility,
        )
    }

    /// 列挙の完了（[`ExpansionTarget::CascadeDestMenu`] 宛）。控えの要求なら結果を受け箱へ入れて
    /// ポップアップへ知らせる。控えに無い（メニューを閉じた後に届いた）完了は捨てる。
    pub fn on_ready(
        state: &mut WindowState,
        job_id: JobId,
        result: Result<Vec<FileItem>, AppError>,
    ) {
        let Some(slot) = state.ui.ui_components.cascade_dest.as_mut() else {
            return;
        };
        let Some(pos) = slot.pending.iter().position(|(id, _)| *id == job_id) else {
            return;
        };
        let (_, key) = slot.pending.remove(pos);
        let inbox = slot.inbox.clone();
        let Some(path) = inbox.node_path(key) else {
            return;
        };
        let listing = match result {
            Ok(dirs) => Ok(flyout_children(
                &path,
                &dirs,
                FLYOUT_ITEM_LIMIT,
                crate::infrastructure::known_folder_names::localized_name,
            )),
            // 取り消しは閉じたときにしか出さない（控えも同時に消える）。
            Err(AppError::OperationCancelled) => return,
            // 失敗を「サブフォルダーはありません」と見せない（読めなかっただけ, #825 と同じ）。
            Err(error) => {
                log::warn!("カスケード宛先メニュー: 列挙に失敗 {path:?}: {error}");
                Err(())
            }
        };
        inbox.deliver(key, listing);
    }

    /// メニューを閉じた。取得中の列挙を取り消して控えを捨てる。
    fn close(state: &mut WindowState) {
        let Some(slot) = state.ui.ui_components.cascade_dest.take() else {
            return;
        };
        if let Some(jm) = state.services.job_manager.as_ref() {
            for (job_id, _) in slot.pending {
                jm.request_cancel(job_id);
            }
        }
    }
}

/// カスケード宛先メニューを開き、選ばれたフォルダーへ転送する
/// （`ModalDialogKind::TransferCascadeMenu` の配送先）。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウで、`GWLP_USERDATA` に有効な
/// `WindowState`（または null）が載っていること。
pub unsafe fn open(window: HWND, transfer: CascadeTransfer) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let folders = state.services.registered_folder_manager.get();
                if folders.is_empty() {
                    // 投函から配送までの間に登録が空になった。開かない（`act` も呼ばれない）ので、
                    // ダイアログの経路で選ばずに閉じたときと同じくフォーカスだけ戻す。
                    super::layout_controller::LayoutController::restore_focus(state);
                    return None;
                }
                // 前のメニューの控えが残っていれば畳む（閉じ損ねの保険）。
                CascadeDestController::close(state);

                let inbox = Rc::new(CascadeInbox::new(window));
                let theme = &state.ui.theme_state.theme;
                let builder = MenuBuilder::new_popup()
                    .ok()?
                    .with_style(MenuPopupStyle::from_theme(theme))
                    .with_lazy_source(inbox.clone());
                let builder = build_roots(builder, &mut inbox.inner.borrow_mut(), &folders);

                state.ui.ui_components.cascade_dest = Some(CascadeDestSlot {
                    inbox: inbox.clone(),
                    active_index: transfer.active_index,
                    pending: Vec::new(),
                });
                let anchor = popup_host::active_list_anchor(state, window);
                Some(PopupRequest::new(builder, window, anchor).with_data((inbox, transfer)))
            },
            move |state, cmd, (inbox, transfer)| {
                CascadeDestController::close(state);
                let dest = inbox.dest_for(cmd);
                // 転送の投入はジョブの投函だけで `wnd_proc` へ再入しない（ダイアログの区間 3 と同じ）。
                FileOperationController::finish_registered_transfer(
                    state,
                    window,
                    transfer.is_move,
                    transfer.active_index,
                    transfer.sources,
                    transfer.tag_keys,
                    dest,
                );
                || {}
            },
        );
    }
}

/// ルートの項目（登録フォルダー）を積む。`cascade` のものは遅延サブメニュー、それ以外は
/// その場で確定する項目。
fn build_roots(
    mut builder: MenuBuilder,
    inner: &mut Inner,
    folders: &[RegisteredFolder],
) -> MenuBuilder {
    for (index, entry) in root_entries(inner, folders).into_iter().enumerate() {
        let label = numbered_label(index, &entry.label);
        builder = match (entry.lazy_key, entry.id) {
            (Some(key), id) => builder.add_lazy_submenu(key, &label, id.unwrap_or(0)),
            (None, Some(id)) => builder.add_item(id, &label),
            (None, None) => builder.add_disabled_item(0, &label),
        };
    }
    builder
}

/// ルート 1 項目ぶん（[`root_entries`] の結果）。
#[derive(Debug, PartialEq)]
struct RootEntry {
    label: String,
    /// その登録フォルダー自身の宛先 id（帯を使い切っていれば `None`）。
    id: Option<usize>,
    /// 遅延サブメニューの key（`cascade = true` のときだけ）。
    lazy_key: Option<usize>,
}

/// 登録フォルダーをルートの項目へ落とす。`cascade` のものはノードを登録し、そのノードの
/// 「このフォルダーへ」をルート項目と同じ id にする（同じ宛先に 2 つの id を使わない）。
fn root_entries(inner: &mut Inner, folders: &[RegisteredFolder]) -> Vec<RootEntry> {
    folders
        .iter()
        .map(|folder| {
            let path = VirtualPath::from_string(&folder.path);
            let id = inner.alloc_dest(path.clone());
            let lazy_key = folder
                .cascade
                .then(|| inner.add_node(path, id.map_or(HereId::Exhausted, HereId::Assigned)));
            RootEntry {
                label: folder.display_label(),
                id,
                lazy_key,
            }
        })
        .collect()
}

/// フォルダー名の `&` を `&&` へ逃がす（`DT_HIDEPREFIX` で消え、アクセラレータに横取りされる）。
fn escape_mnemonic(name: &str) -> String {
    name.replace('&', "&&")
}

fn command(label: &str, id: usize) -> PopupItem {
    PopupItem {
        label: label.to_string(),
        glyph: None,
        enabled: true,
        checked: false,
        kind: PopupItemKind::Command { id },
    }
}

/// 選べない項目。id は「何も選ばれなかった」と同じ 0。
fn disabled(label: &str) -> PopupItem {
    PopupItem {
        label: label.to_string(),
        glyph: None,
        enabled: false,
        checked: false,
        kind: PopupItemKind::Command { id: 0 },
    }
}

fn separator() -> PopupItem {
    PopupItem {
        label: String::new(),
        glyph: None,
        enabled: false,
        checked: false,
        kind: PopupItemKind::Separator,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::breadcrumb::FlyoutEntry;

    fn folder(path: &str, cascade: bool) -> RegisteredFolder {
        let mut folder = RegisteredFolder::new(path.to_string());
        folder.cascade = cascade;
        folder
    }

    fn summary(items: &[PopupItem]) -> Vec<(String, bool, &'static str)> {
        items
            .iter()
            .map(|item| {
                let kind = match item.kind {
                    PopupItemKind::Command { .. } => "cmd",
                    PopupItemKind::LazySubmenu { .. } => "lazy",
                    PopupItemKind::Separator => "sep",
                    _ => "other",
                };
                (item.label.clone(), item.enabled, kind)
            })
            .collect()
    }

    fn entries(names: &[&str], parent: &str) -> FlyoutChildren {
        FlyoutChildren {
            entries: names
                .iter()
                .map(|name| FlyoutEntry {
                    label: name.to_string(),
                    target: VirtualPath::from_string(&format!("{parent}\\{name}")),
                })
                .collect(),
            dropped: 0,
        }
    }

    /// フラグ付きだけが遅延サブメニューになり、その「このフォルダーへ」はルート項目と同じ宛先 id
    /// を指すこと。ここが崩れると、フラグ無しのフォルダーまで開くたびに列挙が走るか、
    /// フラグ付きのフォルダー自身を宛先に選べなくなる。
    #[test]
    fn only_flagged_roots_become_lazy_and_share_their_destination_id() {
        let mut inner = Inner::default();
        let roots = root_entries(
            &mut inner,
            &[folder(r"C:\plain", false), folder(r"D:\tree", true)],
        );
        assert_eq!(roots[0].lazy_key, None);
        let key = roots[1].lazy_key.expect("フラグ付きは遅延サブメニュー");

        let items = inner.level_items(key);
        match items[0].kind {
            PopupItemKind::Command { id } => {
                assert_eq!(
                    Some(id),
                    roots[1].id,
                    "「このフォルダーへ」はルートと同じ id"
                );
                assert_eq!(
                    inner.dest_for(id),
                    Some(VirtualPath::from_string(r"D:\tree"))
                );
            }
            _ => panic!("先頭は「このフォルダーへ」"),
        }
        assert_eq!(
            inner.dest_for(roots[0].id.unwrap()),
            Some(VirtualPath::from_string(r"C:\plain"))
        );
    }

    /// 読み込み中でも「このフォルダーへ」は選べること（遅い FS で列挙を待たずに確定できる）。
    #[test]
    fn lazy_snapshot_shows_here_item_while_loading() {
        crate::tests::i18n::init_i18n();
        let mut inner = Inner::default();
        let key = inner.add_node(VirtualPath::from_string(r"L:\nas"), HereId::Unassigned);
        inner.nodes[key].listing = Listing::Loading;

        let items = inner.level_items(key);
        assert_eq!(
            summary(&items),
            vec![
                (crate::fl!("cascade-dest-here"), true, "cmd"),
                (String::new(), false, "sep"),
                (crate::fl!("cascade-dest-loading"), false, "cmd"),
            ]
        );
    }

    /// 揃った子はそれぞれ遅延サブメニューになり、さらに開けること。上限で落とした件数と、
    /// 子が無いこと・読めなかったことは、それぞれ別の無効項目で見せること。
    #[test]
    fn level_items_lists_children_and_reports_empty_error_and_truncation() {
        crate::tests::i18n::init_i18n();
        let mut inner = Inner::default();
        let key = inner.add_node(VirtualPath::from_string(r"C:\root"), HereId::Unassigned);
        let mut found = entries(&["a&b", "c"], r"C:\root");
        found.dropped = 20;
        inner.store(key, Ok(found));

        let items = inner.level_items(key);
        assert_eq!(
            summary(&items),
            vec![
                (crate::fl!("cascade-dest-here"), true, "cmd"),
                (String::new(), false, "sep"),
                ("a&&b".to_string(), true, "lazy"),
                ("c".to_string(), true, "lazy"),
                (String::new(), false, "sep"),
                (
                    crate::fl!("breadcrumb-flyout-truncated", count = 20),
                    false,
                    "cmd"
                ),
            ]
        );
        // 子を開くと、その子自身が宛先になる。
        let PopupItemKind::LazySubmenu { key: child } = items[2].kind else {
            unreachable!()
        };
        let PopupItemKind::Command { id } = inner.level_items(child)[0].kind else {
            panic!("子の先頭も「このフォルダーへ」")
        };
        assert_eq!(
            inner.dest_for(id),
            Some(VirtualPath::from_string(r"C:\root\a&b"))
        );

        let empty = inner.add_node(VirtualPath::from_string(r"C:\empty"), HereId::Unassigned);
        inner.store(empty, Ok(FlyoutChildren::default()));
        assert_eq!(
            summary(&inner.level_items(empty))[2],
            (crate::fl!("breadcrumb-flyout-empty"), false, "cmd")
        );

        let failed = inner.add_node(VirtualPath::from_string(r"C:\denied"), HereId::Unassigned);
        inner.store(failed, Err(()));
        assert_eq!(
            summary(&inner.level_items(failed))[2],
            (crate::fl!("cascade-dest-error"), false, "cmd")
        );
    }

    /// 帯を使い切ったら「このフォルダーへ」を選べない形で出し、他の帯へはみ出さないこと。
    /// 帯の外（0・別の帯）の id は宛先へ引き戻さないこと。
    #[test]
    fn cascade_ids_map_back_to_their_paths_and_exhaust_gracefully() {
        let mut inner = Inner::default();
        for i in 0..menu::CASCADE_DEST_CMD_CAPACITY {
            let id = inner
                .alloc_dest(VirtualPath::from_string(&format!(r"C:\{i}")))
                .expect("帯の中");
            assert!(id <= menu::CASCADE_DEST_CMD_LAST);
        }
        assert_eq!(inner.alloc_dest(VirtualPath::from_string(r"C:\over")), None);

        let key = inner.add_node(VirtualPath::from_string(r"C:\late"), HereId::Unassigned);
        let items = inner.level_items(key);
        assert!(
            !items[0].enabled,
            "使い切った後の「このフォルダーへ」は選べない"
        );
        assert!(matches!(items[0].kind, PopupItemKind::Command { id: 0 }));

        assert_eq!(inner.dest_for(0), None);
        assert_eq!(inner.dest_for(menu::TAB_SET_CMD_BASE), None);
        assert_eq!(
            inner.dest_for(menu::CASCADE_DEST_CMD_FIRST),
            Some(VirtualPath::from_string(r"C:\0"))
        );
    }

    /// 列挙の要求は 1 ノード 1 回だけ投げ、投函できなければ「読み込めない」へ倒すこと。
    ///
    /// 前者が崩れると、サブメニューを開き直すたび（揃ったときの開き直しを含む）に同じ列挙が
    /// 積まれ、遅い NAS で Concurrent レーンが埋まる。後者が崩れると「読み込み中…」のまま
    /// 二度と変わらない。
    ///
    /// 主窓には**存在しないハンドル**を渡して投函を失敗させる。`HWND(null)` は使えない——
    /// `PostMessageW(NULL, …)` はスレッドのキューへの投函として成功する。
    #[test]
    fn request_lists_each_node_once_and_fails_when_it_cannot_post() {
        let invalid = HWND(0x7FFF_FFF0usize as *mut _);
        assert!(
            !unsafe { IsWindow(Some(invalid)) }.as_bool(),
            "前提: 窓ではない"
        );
        let inbox = CascadeInbox::new(invalid);
        let (fresh, loading, ready) = {
            let mut inner = inbox.inner.borrow_mut();
            let fresh = inner.add_node(VirtualPath::from_string(r"C:\a"), HereId::Unassigned);
            let loading = inner.add_node(VirtualPath::from_string(r"C:\b"), HereId::Unassigned);
            let ready = inner.add_node(VirtualPath::from_string(r"C:\c"), HereId::Unassigned);
            inner.nodes[loading].listing = Listing::Loading;
            inner.store(ready, Ok(FlyoutChildren::default()));
            (fresh, loading, ready)
        };

        inbox.request(fresh, HWND::default());
        assert!(
            matches!(inbox.inner.borrow().nodes[fresh].listing, Listing::Failed),
            "投函できなければ読み込み中のまま残さない"
        );

        let ready_children_before = inbox.inner.borrow().nodes.len();
        inbox.request(loading, HWND::default());
        inbox.request(ready, HWND::default());
        inbox.request(fresh, HWND::default());
        let inner = inbox.inner.borrow();
        assert!(matches!(inner.nodes[loading].listing, Listing::Loading));
        assert!(matches!(inner.nodes[ready].listing, Listing::Ready { .. }));
        assert!(
            matches!(inner.nodes[fresh].listing, Listing::Failed),
            "失敗からは投げ直さない（開き直しで無限に回らない）"
        );
        assert_eq!(inner.nodes.len(), ready_children_before);
    }

    /// 主窓で列挙を投入できない（FS を解決できない・ジョブを投げられない）ときは、ノードを
    /// 「読み込めない」にして控えに積まないこと。積むと、来ない完了を待ち続ける。
    #[test]
    fn a_listing_that_cannot_be_submitted_fails_instead_of_waiting() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        state.services.job_manager = None;
        let inbox = Rc::new(CascadeInbox::new(HWND::default()));
        let key = {
            let mut inner = inbox.inner.borrow_mut();
            let key = inner.add_node(VirtualPath::from_string(r"C:\root"), HereId::Unassigned);
            inner.nodes[key].listing = Listing::Loading;
            key
        };
        state.ui.ui_components.cascade_dest = Some(CascadeDestSlot {
            inbox: inbox.clone(),
            active_index: 0,
            pending: Vec::new(),
        });

        CascadeDestController::on_listing_request(&mut state, key);

        assert!(matches!(
            inbox.inner.borrow().nodes[key].listing,
            Listing::Failed
        ));
        assert!(
            state
                .ui
                .ui_components
                .cascade_dest
                .as_ref()
                .is_some_and(|slot| slot.pending.is_empty())
        );
    }

    /// 控えに無い完了（閉じた後・別の要求）は受け箱へ入れないこと。古い結果で開いている階層を
    /// 描き直すと、選んだ覚えのない一覧が現れる。
    #[test]
    fn on_ready_drops_a_job_that_is_not_pending() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        let inbox = Rc::new(CascadeInbox::new(HWND::default()));
        let key = inbox
            .inner
            .borrow_mut()
            .add_node(VirtualPath::from_string(r"C:\root"), HereId::Unassigned);
        inbox.inner.borrow_mut().nodes[key].listing = Listing::Loading;
        state.ui.ui_components.cascade_dest = Some(CascadeDestSlot {
            inbox: inbox.clone(),
            active_index: 0,
            pending: vec![(JobId::from_raw(7), key)],
        });

        CascadeDestController::on_ready(&mut state, JobId::from_raw(8), Ok(Vec::new()));
        assert!(
            matches!(inbox.inner.borrow().nodes[key].listing, Listing::Loading),
            "別のジョブの完了で書き換えない"
        );

        CascadeDestController::on_ready(&mut state, JobId::from_raw(7), Ok(Vec::new()));
        assert!(matches!(
            inbox.inner.borrow().nodes[key].listing,
            Listing::Ready { .. }
        ));
        assert!(
            state
                .ui
                .ui_components
                .cascade_dest
                .as_ref()
                .is_some_and(|slot| slot.pending.is_empty()),
            "受け取った要求は控えから外す"
        );

        // 閉じた後（控えなし）に届いた完了は何もしない。
        state.ui.ui_components.cascade_dest = None;
        CascadeDestController::on_ready(&mut state, JobId::from_raw(7), Ok(Vec::new()));
    }
}
