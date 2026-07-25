//! ローカル/SMB 選択項目のシェルコンテキストメニュー統合（#797）。
//!
//! ローカル（SMB/UNC 含む）選択項目に対し、シェルの `IContextMenu`（「プログラムから開く」「送る」・
//! 7-Zip / Git / TortoiseGit 等のシェル拡張）を取得し、独自ポップアップメニューへサブメニューとして
//! 合成する。クラウド／アーカイブ／疑似 FS は非ローカルのため対象外（呼び出し側が
//! [`FileOperationController::drag_source_local_paths`] のローカル判定で分岐する）。
//!
//! # コマンド ID 空間
//!
//! 独自コマンド `IDM_*`（100 番台〜、すべて `< 0x8000`）と衝突しないよう、シェル項目には
//! `SHELL_CMD_FIRST..=SHELL_CMD_LAST`（`0x8000..=0xFFFF`）を割り当てる。`TrackPopupMenu` の戻り値が
//! この帯なら [`ShellContextMenu::invoke`] で実行し、それ以外は従来どおり `WM_COMMAND` へ回す。
//! 独自 ID がこの帯へ踏み込んでいないことは、`menu` モジュールの
//! `menu_ids_stay_below_shell_band` テストが [`ALL_MENU_IDS`](crate::presentation::components::menu::ALL_MENU_IDS)
//! 全件について検査する（#1015）。
//!
//! # IContextMenu2/3 メッセージ転送
//!
//! 「送る」等のサブメニュー遅延生成とオーナードローには、メニュー表示中の `WM_INITMENUPOPUP` /
//! `WM_DRAWITEM` / `WM_MEASUREITEM` / `WM_MENUCHAR` を `IContextMenu2::HandleMenuMsg` /
//! `IContextMenu3::HandleMenuMsg2` へ転送する必要がある。これらのメッセージは `TrackPopupMenu` の
//! オーナーウィンドウ（メインウィンドウ）の WndProc へ届くため、アクティブな `ShellContextMenu` を
//! `WindowState` に保持し、WndProc から [`ShellContextMenu::handle_menu_msg`] で転送する。

use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, IContextMenu2, IContextMenu3,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HMENU, SW_SHOWNORMAL, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};
use windows::core::{Interface, PCSTR};

/// シェル項目に割り当てるコマンド ID 帯の下限。独自 `IDM_*`（100 番台〜、すべて `< 0x8000`）と衝突しない。
pub const SHELL_CMD_FIRST: u32 = 0x8000;
/// シェル項目に割り当てるコマンド ID 帯の上限。
pub const SHELL_CMD_LAST: u32 = 0xFFFF;

/// メニュー表示中に保持するシェルコンテキストメニュー。`IContextMenu` と、取得できれば
/// `IContextMenu2` / `IContextMenu3` を併せ持ち、メニューメッセージ転送に使う。
pub struct ShellContextMenu {
    menu: IContextMenu,
    menu2: Option<IContextMenu2>,
    menu3: Option<IContextMenu3>,
}

impl ShellContextMenu {
    /// 選択ローカルパス群のシェル `IContextMenu` を取得し、`hmenu` の `index` 位置へシェル項目を
    /// `QueryContextMenu` で挿入する。取得・挿入に失敗したら `None`（呼び出し側は独自メニューのみ表示）。
    ///
    /// # Safety
    ///
    /// COM 初期化済みの UI スレッドから、有効な `hmenu` を渡して呼ぶこと。
    pub unsafe fn query(paths: &[PathBuf], hmenu: HMENU, index: u32) -> Option<Self> {
        let menu: IContextMenu =
            unsafe { super::shell_binding::shell_ui_object_of::<IContextMenu>(paths) }?;
        // CMF_EXPLORE: Explorer 相当のメニュー構成（既定 verb やサブメニューの並び）を要求する。
        let hr = unsafe {
            menu.QueryContextMenu(
                hmenu,
                index,
                SHELL_CMD_FIRST,
                SHELL_CMD_LAST,
                CMF_NORMAL | CMF_EXPLORE,
            )
        };
        if hr.is_err() {
            return None;
        }
        let menu2 = menu.cast::<IContextMenu2>().ok();
        let menu3 = menu.cast::<IContextMenu3>().ok();
        Some(Self { menu, menu2, menu3 })
    }

    /// コマンド ID がシェル帯（`SHELL_CMD_FIRST..=SHELL_CMD_LAST`）に属するか。
    pub fn contains(cmd: u32) -> bool {
        (SHELL_CMD_FIRST..=SHELL_CMD_LAST).contains(&cmd)
    }

    /// シェル項目を実行する。`cmd` は `TrackPopupMenu` が返したメニューの絶対コマンド ID
    /// （`SHELL_CMD_FIRST` オフセット込み）。`InvokeCommand` には verb ではなくコマンドオフセット
    /// （`MAKEINTRESOURCE` 相当）を渡す。
    ///
    /// # Safety
    ///
    /// 有効な `hwnd`（実行時の親ウィンドウ）から呼ぶこと。
    pub unsafe fn invoke(&self, cmd: u32, hwnd: HWND) {
        let offset = cmd - SHELL_CMD_FIRST;
        let info = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd,
            lpVerb: PCSTR(offset as usize as *const u8),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = unsafe { self.menu.InvokeCommand(&info) };
    }

    /// メニュー表示中のシェル関連メッセージを `IContextMenu2/3` へ転送する。転送した場合は
    /// `Some(LRESULT)`（WndProc はそれを返す）、対象外メッセージなら `None`（通常処理へ）。
    ///
    /// `WM_DRAWITEM` / `WM_MEASUREITEM` はメニュー項目（`wParam == 0`）のときだけ転送し、コントロールの
    /// オーナードロー（ステータスバー等）は転送しない。`IContextMenu3` があれば `HandleMenuMsg2`
    /// （戻り値を `plresult` で受ける）を優先し、無ければ `IContextMenu2::HandleMenuMsg` を使う。
    ///
    /// # Safety
    ///
    /// メニュー表示中（`TrackPopupMenu` のモーダルループ中）に、対応する `msg`/`wparam`/`lparam` で
    /// 呼ぶこと。
    pub unsafe fn handle_menu_msg(
        &self,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match msg {
            WM_INITMENUPOPUP | WM_MENUCHAR => {}
            WM_DRAWITEM | WM_MEASUREITEM => {
                // wParam != 0 はコントロール由来のオーナードロー（メニューではない）。転送しない。
                if wparam.0 != 0 {
                    return None;
                }
            }
            _ => return None,
        }

        if let Some(m3) = &self.menu3 {
            let mut result = LRESULT(0);
            if unsafe { m3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)) }.is_ok() {
                return Some(result);
            }
        }
        if let Some(m2) = &self.menu2 {
            let _ = unsafe { m2.HandleMenuMsg(msg, wparam, lparam) };
            return Some(LRESULT(0));
        }
        None
    }
}
