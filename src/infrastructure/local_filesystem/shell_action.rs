use crate::domain::error::AppError;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu,
    IEnumShellItems, IShellItem, SEE_MASK_INVOKEIDLIST, SHCreateItemFromParsingName,
    SHELLEXECUTEINFOW, SHParseDisplayName, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
    ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, SW_SHOW, SW_SHOWNORMAL,
};
use windows::core::{PCSTR, PCWSTR};

/// ごみ箱（Recycle Bin）シェル名前空間のパース名（`CLSID_RecycleBin`）。
const RECYCLE_BIN_PARSING: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

pub(crate) fn execute(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    shell_execute(path, None, window, SW_SHOWNORMAL)
}

/// ごみ箱内のアイテムを元のパスへ復元する（IContextMenu の `undelete` verb, #563）。
///
/// `trash_paths` は削除時に捕捉した **ごみ箱内ファイルの実体パス**（`C:\$Recycle.Bin\<SID>\$R…`）。
/// `undelete` verb はごみ箱 **シェル名前空間** の項目にしか存在しないため、実体パスを直接
/// `SHCreateItemFromParsingName` でパースした素のファイル項目では実行できない（`E_INVALIDARG`）。
/// そこでごみ箱フォルダーを列挙し、各名前空間項目の実体パスを捕捉済み `$R` パスと突き合わせて
/// 対象を特定し、`QueryContextMenu` でメニュー（verb マップ）を初期化したうえで `undelete` を実行する。
/// ローカル FS とシェル名前空間 FS の双方から共有する。
pub(crate) fn restore_items(
    trash_paths: &[PathBuf],
    window: Option<isize>,
) -> Result<(), AppError> {
    if trash_paths.is_empty() {
        return Ok(());
    }
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    // 残り復元対象（小文字化した実体パス）。名前空間項目にマッチしたら除去する。
    let mut remaining: Vec<String> = trash_paths
        .iter()
        .map(|p| p.to_string_lossy().to_lowercase())
        .collect();

    let bin_wide: Vec<u16> = RECYCLE_BIN_PARSING
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `bin_wide` は null 終端 UTF-16。Shell API（SHCreateItemFromParsingName /
    //         BindToHandler / Next / GetDisplayName）は COM 初期化済みスレッドで呼ぶ必要があり、
    //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
    let bin: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(bin_wide.as_ptr()), None) }
        .map_err(|e| {
        AppError::Io(std::io::Error::other(format!(
            "Failed to open Recycle Bin: {}",
            e
        )))
    })?;
    // SAFETY: `bin` は有効な IShellItem。BHID_EnumItems は列挙ハンドラの正しい BHID。
    let enum_items: IEnumShellItems =
        unsafe { bin.BindToHandler(None, &BHID_EnumItems) }.map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to enumerate Recycle Bin: {}",
                e
            )))
        })?;

    let mut child_arr: [Option<IShellItem>; 1] = [None];
    let mut fetched = 0u32;
    // SAFETY: `enum_items` は有効。Next は child_arr/fetched を埋め、fetched==1 のとき child_arr[0]=Some。
    while !remaining.is_empty()
        && unsafe { enum_items.Next(&mut child_arr, Some(&mut fetched)) }.is_ok()
        && fetched == 1
    {
        let Some(child) = child_arr[0].take() else {
            continue;
        };
        // 名前空間項目の実体パスを、捕捉済みの $R パスと突き合わせる。ごみ箱項目は
        // FILESYSPATH と DESKTOPABSOLUTEPARSING のいずれかが実体パスを返すため両方を見る。
        let fkey = display_name(&child, SIGDN_FILESYSPATH).to_lowercase();
        let pkey = display_name(&child, SIGDN_DESKTOPABSOLUTEPARSING).to_lowercase();
        if let Some(pos) = remaining.iter().position(|t| *t == fkey || *t == pkey) {
            invoke_undelete(&child, hwnd)?;
            remaining.swap_remove(pos);
        }
    }

    if !remaining.is_empty() {
        return Err(AppError::PathNotFound(format!(
            "ごみ箱内に復元対象が見つかりませんでした（未処理 {} 件）",
            remaining.len()
        )));
    }
    Ok(())
}

/// ごみ箱名前空間項目に `undelete`（元に戻す）verb を実行する。`QueryContextMenu` で
/// ハンドラのメニュー（verb マップ）を初期化してから `InvokeCommand` する必要がある（#563）。
fn invoke_undelete(item: &IShellItem, hwnd: HWND) -> Result<(), AppError> {
    // SAFETY: `item` は有効な IShellItem。BHID_SFUIObject は UI オブジェクト（IContextMenu）の BHID。
    let ctx_menu: IContextMenu =
        unsafe { item.BindToHandler(None, &BHID_SFUIObject) }.map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to get IContextMenu: {}",
                e
            )))
        })?;

    // SAFETY: CreatePopupMenu は有効な HMENU を返す。失敗時は Err。
    let menu = unsafe { CreatePopupMenu() }.map_err(|e| {
        AppError::Io(std::io::Error::other(format!(
            "Failed to create menu: {}",
            e
        )))
    })?;

    // SAFETY: `ctx_menu`/`menu` は有効。QueryContextMenu はハンドラの verb マップを構築する。
    //         成功 HRESULT に項目数が載るが本処理では使わない。続く InvokeCommand は名前付き
    //         verb（b"undelete\0"）を実行する。`verb` は静的な null 終端バイト列なので有効。
    let res = unsafe {
        let _ = ctx_menu.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL);
        let verb = b"undelete\0";
        let invoke_info = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd,
            lpVerb: PCSTR(verb.as_ptr()),
            nShow: 1, // SW_SHOWNORMAL
            ..Default::default()
        };
        ctx_menu.InvokeCommand(&invoke_info).map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to restore item: {}",
                e
            )))
        })
    };
    // SAFETY: `menu` は CreatePopupMenu で得た有効ハンドル。破棄して解放する。
    unsafe {
        let _ = DestroyMenu(menu);
    }
    res
}

/// IShellItem の表示名を指定 SIGDN 形式で取得する（失敗時は空文字列）。
fn display_name(item: &IShellItem, kind: SIGDN) -> String {
    // SAFETY: `item` は有効な IShellItem。GetDisplayName 成功時は CoTaskMemAlloc 確保の
    //         null 終端 UTF-16 を返すため、文字列化後に CoTaskMemFree で解放する。
    unsafe {
        match item.GetDisplayName(kind) {
            Ok(pwstr) if !pwstr.is_null() => {
                let s = pwstr.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pwstr.as_ptr() as *const _));
                s
            }
            _ => String::new(),
        }
    }
}

pub(crate) fn edit(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    shell_execute(path, Some(windows::core::w!("edit")), window, SW_SHOW)
}

/// OS のプロパティシートを開く（#1514）。ローカル FS とシェル名前空間 FS の双方から共有する。
///
/// `properties` verb は **`ShellExecuteW` では起動できない**。同一環境での実測で
/// `ShellExecuteW(hwnd, "properties", …)` は 31（`SE_ERR_NOASSOC`）を返し、
/// `ShellExecuteEx` + `SEE_MASK_INVOKEIDLIST` はプロパティシートの表示まで成功した。
/// プロパティシートはコンテキストメニューハンドラー（`IContextMenu`）経由でしか開けず、
/// その経路に入るにはアイテムの IDList が要る、という Win32 の仕様による。
///
/// アイテムの指定は `lpFile` の文字列ではなく **`SHParseDisplayName` で解決した PIDL**
/// （`lpIDList`）で渡す。この関数にはローカルの実体パスだけでなく、`ShellFileSystem` が持つ
/// シェルの**解析名**（ごみ箱等の `::{CLSID}\…`）も入ってくるため、パス形に依存しない
/// 指定にして 1 経路で両方を扱う。
pub(crate) fn show_properties(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    // `String` を経由すると、Windows では有効な未対サロゲートを含む名前が U+FFFD に化けて
    // 実在しないパスを解決しにいく。`OsStr` から直接 UTF-16 にする。
    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `path_wide` は null 終端 UTF-16。`pidl` は成功時に CoTaskMemAlloc 確保の
    //         ITEMIDLIST を受け取る出力引数（失敗時は書き換えられない）。
    //         SHParseDisplayName は COM 初期化済みスレッドで呼ぶ必要があり、
    //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
    unsafe { SHParseDisplayName(PCWSTR(path_wide.as_ptr()), None, &mut pidl, 0, None) }.map_err(
        |e| AppError::PathNotFound(format!("Failed to parse shell path for properties: {}", e)),
    )?;

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd,
        lpVerb: windows::core::w!("properties"),
        lpIDList: pidl as *mut std::ffi::c_void,
        nShow: SW_SHOW.0,
        ..Default::default()
    };

    // SAFETY: `info` は size を埋めた有効な SHELLEXECUTEINFOW。`lpVerb` は static な null 終端
    //         文字列、`lpIDList` は直前に得た有効な PIDL で、呼び出しの間は生存している。
    let result = unsafe { ShellExecuteExW(&mut info) };
    // SAFETY: `pidl` は SHParseDisplayName が CoTaskMemAlloc で確保したもの。呼び出しは
    //         同期的に終わっている（プロパティシート自身はシェルが別スレッドで持つ）ので、
    //         ここで解放してよい。
    unsafe { CoTaskMemFree(Some(pidl as *const _)) };

    result.map_err(|e| {
        AppError::Io(std::io::Error::other(format!(
            "ShellExecuteExW(properties) failed: {} (hInstApp: {})",
            e, info.hInstApp.0 as usize
        )))
    })
}

fn shell_execute(
    path: &Path,
    verb: Option<PCWSTR>,
    window: Option<isize>,
    show_cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
) -> Result<(), AppError> {
    let path_str = path.to_string_lossy();
    let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = window.map(|w| HWND(w as *mut _));

    unsafe {
        let result = ShellExecuteW(
            hwnd,
            verb.unwrap_or(PCWSTR::null()),
            PCWSTR(path_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            show_cmd,
        );

        if result.0 as usize <= 32 {
            return Err(AppError::Io(std::io::Error::other(format!(
                "ShellExecuteW failed with error code: {:?}",
                result.0
            ))));
        }
    }
    Ok(())
}
