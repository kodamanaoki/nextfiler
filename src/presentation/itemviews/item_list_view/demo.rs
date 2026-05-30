//! `ItemListView` の実機検証用デモ。
//!
//! 環境変数 `NEXTFILER_ITEMLISTVIEW` が設定されているとき、`main` から本関数を呼び出して
//! 合成した大量アイテム（10 万件）を載せたトップレベル窓を開き、details 描画・列表示・
//! 仮想スクロールに加え、#480 Phase D で追加した選択・入力（クリック / Shift / Ctrl /
//! 矢印キー / End / PageUp/Down / Space / Home=全チェックトグル / チェックボックス）を実機で
//! 確認する。キー割り当ては現行アプリの keyboard 層に合わせてある（`Ctrl+A` はインクリメンタル
//! サーチ用に予約のため扱わない）。実データ配線（`current_items` → モデル → ビュー）と既存
//! ListView の差し替えは #494（Phase G）のスコープで、ここでは独立した検証経路に留める。

use super::ItemListView;
use crate::application::item_model::FileItemModel;
use crate::domain::file_system::{FileItem, FileType};
use crate::presentation::dark_mode::{self, app_mode};
use crate::presentation::theme::{Theme, ThemeMode};

use std::path::PathBuf;
use std::sync::Once;
use std::time::{Duration, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GW_CHILD, GetClientRect,
    GetMessageW, GetWindow, MSG, MoveWindow, PostQuitMessage, RegisterClassW, SW_SHOW, ShowWindow,
    TranslateMessage, WINDOW_EX_STYLE, WM_DESTROY, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::w;

static HOST_CLASS_ONCE: Once = Once::new();
const HOST_ITEM_COUNT: usize = 100_000;

/// デモ窓を開いてメッセージループを回す。窓を閉じると戻る。
///
/// テーマは環境変数 `NEXTFILER_ITEMLISTVIEW` の値で選ぶ:
/// `dark` = ダーク固定 / `light` = ライト固定 / それ以外（`1` 等）= システム追随。
pub fn run_demo() -> Result<(), windows::core::Error> {
    ensure_host_class();

    let mut theme = Theme::new(&None);
    theme.mode = ThemeMode::from(
        std::env::var("NEXTFILER_ITEMLISTVIEW")
            .unwrap_or_default()
            .as_str(),
    );
    let is_dark = theme.get_current_mode() == ThemeMode::Dark;
    // 標準スクロールバー等の非クライアントがダークを許可するようアプリモードを先に設定する。
    dark_mode::set_preferred_app_mode(if is_dark {
        app_mode::FORCE_DARK
    } else {
        app_mode::FORCE_LIGHT
    });

    let host = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("NextFilerItemListViewDemoHost"),
            w!("ItemListView Demo (#490)"),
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

    // 所有モデル（Vec を保持）をビューへ渡す。ビューがモデルを所有するため寿命管理は不要。
    let model = FileItemModel::new(build_items(HOST_ITEM_COUNT));
    let view = ItemListView::new(host, 1, &theme)?;
    view.set_model(Box::new(model));

    // 子をクライアント全体に広げる。
    unsafe {
        let mut rc = windows::Win32::Foundation::RECT::default();
        let _ = GetClientRect(host, &mut rc);
        view.resize(0, 0, rc.right, rc.bottom);
        let _ = ShowWindow(host, SW_SHOW);
        let _ = UpdateWindow(host);
    }

    // メッセージループ。`view` はループ中ずっと生存させる必要がある。
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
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
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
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
