use crate::domain::error::AppError;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu,
    IEnumShellItems, IShellItem, SEE_MASK_INVOKEIDLIST, SHCreateItemFromParsingName,
    SHELLEXECUTEINFOW, SHEmptyRecycleBinW, SHParseDisplayName, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, SW_SHOW, SW_SHOWNORMAL,
};
use windows::core::{PCSTR, PCWSTR};

use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;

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

    // 列挙は先に全件済ませる（#1326）。以前は「対象が揃った時点で `Next` をやめる」形だったが、
    // `undelete` は列挙中のごみ箱の中身を書き換えるため、列挙子を進めながら復元していた。
    // 重い `GetDisplayName` は以下のループ内なので、早期打ち切りは実質そのまま効く。
    for child in enumerate_recycle_bin()? {
        if remaining.is_empty() {
            break;
        }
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
        return Err(AppError::RestoreFailed(remaining.len()));
    }
    Ok(())
}

/// ごみ箱の全項目を元のパスへ復元する（#1326）。
///
/// [`restore_items`] と違い突き合わせる対象を持たないので、列挙した項目すべてに `undelete` を
/// 実行する。**1 件の失敗で打ち切らない**——元の場所が失われている項目（削除元のフォルダーごと
/// 消えている等）は Explorer でも復元できず、そこで止めると後続の復元できる項目まで巻き添えに
/// なる。失敗件数だけを集めて最後にまとめて返す。
pub(crate) fn restore_all_items(window: Option<isize>) -> Result<(), AppError> {
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let mut failed = 0usize;
    for child in enumerate_recycle_bin()? {
        if let Err(e) = invoke_undelete(&child, hwnd) {
            log::warn!(
                "restore_all_items: 復元に失敗しました（{}）: {}",
                display_name(&child, SIGDN_NORMALDISPLAY),
                e
            );
            failed += 1;
        }
    }

    if failed > 0 {
        return Err(AppError::RestoreFailed(failed));
    }
    Ok(())
}

/// ごみ箱を空にする（#1326）。
///
/// 確認ダイアログ・進捗表示・完了音はすべてシェルに任せる（`SHERB_*` を立てない）。恒久削除の
/// 確認をアプリ側でも出すと、シェルの件数入りダイアログと合わせて同じ問いが 2 回出る。
///
/// `pszrootpath` に `None` を渡すと**全ドライブ**のごみ箱が対象になる。Explorer の
/// 「ごみ箱を空にする」と同じ挙動で、ドライブごとに分けて空にする UI は持たない。
pub(crate) fn empty_recycle_bin(window: Option<isize>) -> Result<(), AppError> {
    let hwnd = window.map(|w| HWND(w as *mut _));

    // SAFETY: `hwnd` は呼び出し元のウィンドウか None。`pszrootpath` に PCWSTR::null() を渡すのは
    //         「全ドライブ」を意味する正規の指定（ドキュメント通り）。この API は同期実行で、
    //         確認ダイアログを自前で出すため UI スレッドから呼ぶ。
    match unsafe { SHEmptyRecycleBinW(hwnd, PCWSTR::null(), 0) } {
        Ok(()) => Ok(()),
        // 確認ダイアログで「いいえ」を選んだだけ。**失敗ではない**ので通知もしない
        // （ここを素通しにすると、キャンセルするたび「入出力エラー」のモーダルが出る）。
        Err(e) if e.code() == HRESULT_FROM_WIN32_ERROR_CANCELLED => Ok(()),
        Err(e) => Err(AppError::Io(std::io::Error::other(format!(
            "Failed to empty Recycle Bin: {}",
            e
        )))),
    }
}

/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)`。`SHEmptyRecycleBin` の確認ダイアログでユーザーが
/// 「いいえ」を選んだときに返る（#1326）。
const HRESULT_FROM_WIN32_ERROR_CANCELLED: windows::core::HRESULT =
    windows::core::HRESULT(0x800704C7u32 as i32);

/// ごみ箱シェル名前空間を列挙して全項目を集める（#1326）。
///
/// 列挙しながら `undelete` すると、ごみ箱の中身が変わる最中に `IEnumShellItems` を進めることに
/// なる。**先に全件を集めてから**復元へ移ることで、列挙子の状態と実際の中身がずれない。
fn enumerate_recycle_bin() -> Result<Vec<IShellItem>, AppError> {
    let bin_wide: Vec<u16> = RECYCLE_BIN_PARSING_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `bin_wide` は null 終端 UTF-16。Shell API（SHCreateItemFromParsingName /
    //         BindToHandler / Next）は COM 初期化済みスレッドで呼ぶ必要があり、本アプリの
    //         メインスレッドは起動時に、ジョブのワーカースレッドは `ComScope` で初期化している。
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

    let mut items = Vec::new();
    loop {
        let mut child_arr: [Option<IShellItem>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: `enum_items` は有効。Next は child_arr/fetched を埋め、fetched==1 のとき
        //         child_arr[0]=Some。
        //
        // **`is_ok()` でループ条件にしない**（PR#1585 のレビュー指摘）。`Next` は終端の
        // `S_FALSE`（`Ok` + `fetched == 0`）とは別に、列挙の失敗も返す。両方を「抜ける条件」で
        // 束ねると、途中で失敗したときにそこまでの prefix を全件として返してしまう——
        // `restore_all_items` は残りに触れないまま `failed == 0` で成功完了するので、
        // **ごみ箱に項目が残ったまま「すべて復元しました」になる**。終端だけを正常とする。
        unsafe { enum_items.Next(&mut child_arr, Some(&mut fetched)) }.map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "Failed to enumerate Recycle Bin: {}",
                e
            )))
        })?;
        if fetched != 1 {
            break;
        }
        let Some(child) = child_arr[0].take() else {
            break;
        };
        items.push(child);
    }
    Ok(items)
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
    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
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
