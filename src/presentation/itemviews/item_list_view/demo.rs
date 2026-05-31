//! `ItemListView` の実機検証用デモ。
//!
//! 環境変数 `NEXTFILER_ITEMLISTVIEW` が設定されているとき、`main` から本関数を呼び出して
//! オーナードロー統一ビューを実機で確認する。値で 2 つの検証モードを切り替える:
//!
//! - 既定（`1` / `dark` / `light` 等）= **List モード**。合成した大量アイテム（10 万件）を載せ、
//!   details 描画・列表示・仮想スクロール（#490 Phase C）、選択・入力（#480 Phase D）、
//!   可視範囲ベースの非同期アイコン解決（#492 Phase E）を確認する。
//! - `tree` を含む値 = **Tree モード**（#493 Phase F）。`TreeItemModel` を載せ、インデント・
//!   展開トグル（▶/▼）・展開時の遅延 populate（子取得）・展開/折り畳み・選択を確認する。
//!
//! List モードのパイプライン（デモ駆動）:
//! - ホスト窓の `GWLP_USERDATA` に [`DemoState`]（ビュー＋ [`RolesPipeline`]＝[`ViewportRolesUpdater`]
//!   ＋ワーカー送信端）を保持する。
//! - `ItemListView` がスクロール/リサイズ時に親へ送る `WM_NOTIFY`（`ILVN_SCROLL_BEGIN` /
//!   `ILVN_SCROLL_END` / `ILVN_VIEWPORT_CHANGED`）を受けて pause / resume / update_viewport
//!   を駆動する（実アプリの `pane_controller` と同じ流儀）。
//! - 解決ジョブはワーカースレッドが [`DefaultRoleResolver`] で処理し（進行を視認できるよう
//!   僅かに遅延）、結果を `WM_APP_DEMO_ROLE_RESOLVED` で UI スレッドへ返して
//!   [`ItemListView::apply_resolved_icon`] で 1 行ずつ差し替える。
//!
//! Tree モードの遅延 populate（デモ駆動）:
//! - ノード展開で子が未ロードのとき、ビューが親へ `ILVN_EXPAND_NEEDED` を送る。
//! - ホストは [`ItemListView::take_pending_expand`] でノードハンドルを取り出し、
//!   [`ItemListView::node_load_path`] のパスから合成した子を生成して
//!   [`ItemListView::set_children`] で戻す（実アプリでは `tree_controller` が非同期ジョブで担う）。
//!
//! 実データ配線（`current_items` → モデル → ビュー）と既存 ListView/TreeView の差し替えは #494
//! （Phase G）のスコープで、ここでは独立した検証経路に留める。
//!
//! [roles_updater]: crate::application::roles_updater

use super::{
    ILVN_EXPAND_NEEDED, ILVN_SCROLL_BEGIN, ILVN_SCROLL_END, ILVN_VIEWPORT_CHANGED, ItemListView,
    ViewMode,
};
use crate::application::item_model::FileItemModel;
use crate::application::job_manager::JobId;
use crate::application::roles_updater::{
    DefaultRoleResolver, RoleItem, RoleKind, RoleResolver, RoleValue, ViewId, ViewportRolesUpdater,
};
use crate::application::tree_item_model::TreeItemModel;
use crate::domain::file_system::{FileItem, FileType};
use crate::presentation::dark_mode::{self, app_mode};
use crate::presentation::theme::{Theme, ThemeMode};

use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::NMHDR;
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GW_CHILD, GWLP_USERDATA,
    GetClientRect, GetMessageW, GetWindow, GetWindowLongPtrW, MSG, MoveWindow, PostMessageW,
    PostQuitMessage, RegisterClassW, SW_SHOW, SetWindowLongPtrW, ShowWindow, TranslateMessage,
    WINDOW_EX_STYLE, WM_APP, WM_DESTROY, WM_NOTIFY, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::w;

static HOST_CLASS_ONCE: Once = Once::new();
const HOST_ITEM_COUNT: usize = 100_000;
/// デモ用 ViewId（実アプリの Tab.view_id とは無関係な固定値）。
const DEMO_VIEW_ID: ViewId = ViewId(1);
/// 子ウィンドウ ID。
const DEMO_CHILD_ID: i32 = 1;
/// ワーカーが解決結果を返すための、ホスト窓宛の私的メッセージ。
/// `wparam` = アイテム index、`lparam` = 解決済み iIcon。
const WM_APP_DEMO_ROLE_RESOLVED: u32 = WM_APP + 1;

/// Tree モードで子を生成する最大の深さ（これ以上はファイルのみ）。
const TREE_MAX_DEPTH: usize = 5;

/// List モードの非同期アイコン解決パイプライン。
struct RolesPipeline {
    /// 可視範囲ロール解決の中央管理。
    updater: ViewportRolesUpdater,
    /// ロール解決対象のビュー ID。
    view_id: ViewId,
    /// ワーカースレッドへ解決対象を送る送信端（drop でワーカーが終了する）。
    tx: Sender<RoleItem>,
    /// 投入ジョブに振る連番（in-flight 管理用の擬似 JobId）。
    job_counter: u64,
}

/// ホスト窓が保持するデモ全体の状態。`GWLP_USERDATA` に `Box` で格納する。
struct DemoState {
    /// 検証対象のビュー。
    view: ItemListView,
    /// List モードのアイコン解決パイプライン。Tree モードでは `None`。
    roles: Option<RolesPipeline>,
}

impl DemoState {
    /// スクロール開始: 新規投入を止める（List モードのみ）。
    fn pause(&mut self) {
        if let Some(roles) = self.roles.as_mut() {
            roles.updater.pause(roles.view_id);
        }
    }

    /// 現在の可視範囲で未解決アイテムを投入する（List モードのみ）。
    fn submit_current_viewport(&mut self) {
        let range = self.view.viewport_range();
        let Some(roles) = self.roles.as_mut() else {
            return;
        };
        let RolesPipeline {
            ref mut updater,
            ref tx,
            ref mut job_counter,
            view_id,
        } = *roles;
        updater.update_viewport(
            view_id,
            range,
            |item, _kind| submit_job(tx, job_counter, item),
            |_id| {},
        );
    }

    /// スクロール停止: 投入を再開し、最新の可視範囲で再投入する（List モードのみ）。
    fn resume_and_submit(&mut self) {
        if let Some(roles) = self.roles.as_mut() {
            let RolesPipeline {
                ref mut updater,
                ref tx,
                ref mut job_counter,
                view_id,
            } = *roles;
            updater.resume(
                view_id,
                |item, _kind| submit_job(tx, job_counter, item),
                |_id| {},
            );
        }
        self.submit_current_viewport();
    }

    /// Tree モードの遅延 populate。展開待ちノードの子を合成して取り付ける。
    fn populate_pending_expand(&self) {
        let Some(node) = self.view.take_pending_expand() else {
            return;
        };
        let Some(path) = self.view.node_load_path(node) else {
            return;
        };
        self.view.set_children(node, gen_tree_children(&path));
    }
}

/// 1 アイテムをワーカーへ送り、擬似 JobId を払い出す（cancel はデモでは no-op）。
fn submit_job(tx: &Sender<RoleItem>, job_counter: &mut u64, item: &RoleItem) -> JobId {
    let _ = tx.send(item.clone());
    let id = JobId::from_raw(*job_counter);
    *job_counter += 1;
    id
}

/// `GWLP_USERDATA` から `DemoState` への可変参照を取り出す。
unsafe fn demo_state_mut<'a>(hwnd: HWND) -> Option<&'a mut DemoState> {
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DemoState).as_mut() }
}

/// デモ窓を開いてメッセージループを回す。窓を閉じると戻る。
///
/// テーマ・モードは環境変数 `NEXTFILER_ITEMLISTVIEW` の値で選ぶ:
/// `tree` を含む = Tree モード（テーマはシステム追随）。それ以外は List モードで、
/// `dark` = ダーク固定 / `light` = ライト固定 / その他（`1` 等）= システム追随。
pub fn run_demo() -> Result<(), windows::core::Error> {
    ensure_host_class();

    let raw = std::env::var("NEXTFILER_ITEMLISTVIEW").unwrap_or_default();
    let tree = raw.contains("tree");

    let mut theme = Theme::new(&None);
    theme.mode = ThemeMode::from(raw.as_str());
    let is_dark = theme.get_current_mode() == ThemeMode::Dark;
    // 標準スクロールバー等の非クライアントがダークを許可するようアプリモードを先に設定する。
    dark_mode::set_preferred_app_mode(if is_dark {
        app_mode::FORCE_DARK
    } else {
        app_mode::FORCE_LIGHT
    });

    let title = if tree {
        w!("ItemListView Demo (#493 tree mode)")
    } else {
        w!("ItemListView Demo (#492 async icons)")
    };

    let host = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("NextFilerItemListViewDemoHost"),
            title,
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1000,
            700,
            None,
            None,
            None,
            None,
        )?
    };

    theme.apply_dark_titlebar(host);

    let demo = if tree {
        build_tree_demo(host, &theme)?
    } else {
        build_list_demo(host, &theme)?
    };
    unsafe {
        SetWindowLongPtrW(host, GWLP_USERDATA, Box::into_raw(demo) as isize);
    }

    // 子をクライアント全体に広げる。WM_SIZE → ILVN_VIEWPORT_CHANGED で初回 update_viewport が走る。
    // MoveWindow は子 WM_SIZE → 親 WM_NOTIFY を同期発火させるため、ここでは DemoState を
    // 借用したまま resize してはならない（WM_NOTIFY ハンドラが二重 &mut 借用してしまう）。
    // 子ハンドルは GW_CHILD で取得して直接 MoveWindow する。
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(host, &mut rc);
        if let Ok(child) = GetWindow(host, GW_CHILD) {
            let _ = MoveWindow(child, 0, 0, rc.right, rc.bottom, true);
        }
        let _ = ShowWindow(host, SW_SHOW);
        let _ = UpdateWindow(host);
    }

    // メッセージループ。`DemoState`（とビュー）はホスト窓が破棄されるまで生存する。
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
}

/// List モードのデモ状態（10 万件＋非同期アイコン解決パイプライン）を組み立てる。
fn build_list_demo(host: HWND, theme: &Theme) -> Result<Box<DemoState>, windows::core::Error> {
    let items = build_items(HOST_ITEM_COUNT);
    let role_items = build_role_items(&items);

    let view = ItemListView::new(host, DEMO_CHILD_ID, theme)?;
    view.set_model(Box::new(FileItemModel::new(items)));

    let tx = spawn_resolver_worker(host);
    let mut updater = ViewportRolesUpdater::new();
    updater.set_items(DEMO_VIEW_ID, role_items, |_| {});
    Ok(Box::new(DemoState {
        view,
        roles: Some(RolesPipeline {
            updater,
            view_id: DEMO_VIEW_ID,
            tx,
            job_counter: 1,
        }),
    }))
}

/// Tree モードのデモ状態（合成ツリー＋遅延 populate）を組み立てる。アイコン解決は使わない。
fn build_tree_demo(host: HWND, theme: &Theme) -> Result<Box<DemoState>, windows::core::Error> {
    let view = ItemListView::new_with_mode(host, DEMO_CHILD_ID, theme, ViewMode::Tree)?;
    view.set_model(Box::new(TreeItemModel::new(build_tree_roots())));
    Ok(Box::new(DemoState { view, roles: None }))
}

/// ワーカースレッドを起動し、解決対象 `RoleItem` を送る送信端を返す。
///
/// ワーカーは [`DefaultRoleResolver`] でアイコンを解決し（合成パスは実在しないため
/// `is_virtual = true` で拡張子ベース解決になる）、結果を `WM_APP_DEMO_ROLE_RESOLVED`
/// でホスト窓へ返す。送信端 (`tx`) が drop されると `recv` が終了しスレッドも終わる。
fn spawn_resolver_worker(host: HWND) -> Sender<RoleItem> {
    let (tx, rx) = mpsc::channel::<RoleItem>();
    // HWND は Send でないため raw 値で渡し、ワーカー側で再構築する（PostMessage はスレッド安全）。
    let host_raw = host.0 as isize;
    thread::spawn(move || {
        let resolver = DefaultRoleResolver;
        let host = HWND(host_raw as _);
        while let Ok(item) = rx.recv() {
            // 解決の進行を実機で視認できるよう僅かに遅延させる。
            thread::sleep(Duration::from_millis(20));
            if let Ok(RoleValue::Icon(icon)) = resolver.resolve(&item, RoleKind::Icon) {
                unsafe {
                    let _ = PostMessageW(
                        Some(host),
                        WM_APP_DEMO_ROLE_RESOLVED,
                        WPARAM(item.index),
                        LPARAM(icon as isize),
                    );
                }
            }
        }
    });
    tx
}

fn ensure_host_class() {
    HOST_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: w!("NextFilerItemListViewDemoHost"),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                // 唯一の子（ItemListView）をクライアント全体に追従させる。
                if let Ok(child) = GetWindow(hwnd, GW_CHILD) {
                    let width = (lparam.0 & 0xFFFF) as i32;
                    let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                    let _ = MoveWindow(child, 0, 0, width, height, true);
                }
                LRESULT(0)
            }
            WM_NOTIFY => {
                // 子ビューからの通知でロール解決（List）/ 遅延 populate（Tree）を駆動する。
                let nmhdr = lparam.0 as *const NMHDR;
                if !nmhdr.is_null() {
                    let code = (*nmhdr).code;
                    if let Some(demo) = demo_state_mut(hwnd) {
                        match code {
                            ILVN_SCROLL_BEGIN => demo.pause(),
                            ILVN_SCROLL_END => demo.resume_and_submit(),
                            ILVN_VIEWPORT_CHANGED => demo.submit_current_viewport(),
                            ILVN_EXPAND_NEEDED => demo.populate_pending_expand(),
                            _ => {}
                        }
                    }
                }
                LRESULT(0)
            }
            WM_APP_DEMO_ROLE_RESOLVED => {
                let index = wparam.0;
                let icon = lparam.0 as i32;
                if let Some(demo) = demo_state_mut(hwnd)
                    && let Some(roles) = demo.roles.as_mut()
                    // 古い結果（範囲外で破棄済み）は mark_resolved が false を返す。
                    && roles
                        .updater
                        .mark_resolved(roles.view_id, index, RoleKind::Icon)
                {
                    demo.view.apply_resolved_icon(index, icon);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DemoState;
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    // tx が drop されワーカーが終了、view が drop され子窓も破棄される。
                    drop(Box::from_raw(ptr));
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// モデル用合成アイテムから、ロール解決入力 `RoleItem` を作る。
///
/// 合成パスは実在しないため `is_virtual = true` とし、`DefaultRoleResolver` が
/// `SHGFI_USEFILEATTRIBUTES` 経由で拡張子別アイコンを返すようにする（仮→実が視認可能）。
fn build_role_items(items: &[FileItem]) -> Vec<RoleItem> {
    items
        .iter()
        .enumerate()
        .map(|(i, it)| RoleItem {
            index: i,
            path: it.path.clone(),
            file_type: it.file_type,
            name: it.name.clone(),
            is_virtual: true,
        })
        .collect()
}

/// 検証用の合成アイテムを生成する。先頭に `..`、続けてフォルダー群、その後ファイル群。
fn build_items(count: usize) -> Vec<FileItem> {
    let mut items = Vec::with_capacity(count);
    items.push(FileItem::new(
        "..".to_string(),
        PathBuf::from(".."),
        FileType::ParentDir,
        0,
        None,
        0,
    ));

    let exts = ["txt", "rs", "png", "zip", "md", "json"];
    for i in 1..count {
        let is_dir = i % 7 == 0;
        if is_dir {
            let name = format!("folder_{i:06}");
            let path = PathBuf::from(&name);
            items.push(FileItem::new(name, path, FileType::Directory, 0, None, 0));
        } else {
            let ext = exts[i % exts.len()];
            let name = format!("file_{i:06}.{ext}");
            let path = PathBuf::from(&name);
            let size = (i as u64 * 137) % 5_000_000;
            let mtime = UNIX_EPOCH + Duration::from_secs(1_600_000_000 + i as u64 * 60);
            items.push(FileItem::new(
                name,
                path,
                FileType::File,
                size,
                Some(mtime),
                0,
            ));
        }
    }
    items
}

/// Tree モードのルートノード群（フォルダー 6 個）を作る。
fn build_tree_roots() -> Vec<FileItem> {
    (0..6)
        .map(|i| {
            let name = format!("node_{i}");
            let path = PathBuf::from(&name);
            FileItem::new(name, path, FileType::Directory, 0, None, 0)
        })
        .collect()
}

/// 遅延 populate で `parent` の子を合成する。`TREE_MAX_DEPTH` 未満ではサブフォルダー 3 個＋
/// ファイル 2 個、最大深さ以上ではファイルのみを返す。深さはパスのコンポーネント数で測る。
fn gen_tree_children(parent: &Path) -> Vec<FileItem> {
    let depth = parent.components().count();
    let mut children = Vec::new();
    if depth < TREE_MAX_DEPTH {
        for i in 0..3 {
            let name = format!("dir_{depth}_{i}");
            let path = parent.join(&name);
            children.push(FileItem::new(name, path, FileType::Directory, 0, None, 0));
        }
    }
    let exts = ["txt", "rs", "png", "md"];
    for i in 0..2 {
        let ext = exts[(depth + i) % exts.len()];
        let name = format!("file_{depth}_{i}.{ext}");
        let path = parent.join(&name);
        let size = ((depth as u64 + 1) * 1000 + i as u64) % 5_000_000;
        children.push(FileItem::new(
            name,
            path,
            FileType::File,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(1_600_000_000)),
            0,
        ));
    }
    children
}
