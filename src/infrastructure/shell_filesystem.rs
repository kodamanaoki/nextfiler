#![warn(clippy::undocumented_unsafe_blocks)]

use crate::domain::{
    error::AppError,
    file_system::{FileItem, FileSystem, FileType, ListingSink, ShellActionFileSystem},
};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use windows::Win32::System::SystemServices::SFGAO_FLAGS;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::core::PCWSTR;

pub struct ShellFileSystem;

impl Default for ShellFileSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellFileSystem {
    pub fn new() -> Self {
        Self
    }
}

/// Shell API が CoTaskMemAlloc で確保した PWSTR を Rust String に変換し、CoTaskMemFree で解放する。
///
/// # Safety
/// - `pwstr` は Shell API（GetDisplayName など）が返した CoTaskMemAlloc 確保済みの
///   null 終端 UTF-16 文字列ポインタでなければならない。
/// - `pwstr` が null の場合は空文字列を返し、解放は行わない。
/// - 呼び出し後 `pwstr` は解放済みとなるため、同一ポインタを再利用してはならない。
unsafe fn pwstr_to_string(pwstr: windows::core::PWSTR) -> String {
    if pwstr.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: pwstr が非 null であることを確認済み。Shell API が CoTaskMemAlloc で確保した
    //         null 終端 UTF-16 配列を指しており、ポインタ加算は null 終端まで有効範囲内。
    unsafe {
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: pwstr.0 は有効な len 要素の UTF-16 配列を指している。
    let slice = unsafe { std::slice::from_raw_parts(pwstr.0, len) };
    let s = String::from_utf16_lossy(slice);
    // SAFETY: pwstr は CoTaskMemAlloc で確保されたポインタなので CoTaskMemFree で解放する。
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _)) };
    s
}

impl FileSystem for ShellFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let path_str = path.to_string_lossy();
        let wide_path: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

        // SAFETY: `wide_path` は null 終端 UTF-16 文字列。Shell API
        //         （SHCreateItemFromParsingName, BindToHandler, Next, GetDisplayName）は
        //         COM 初期化済みスレッドで呼ぶ必要があり、本アプリのメインスレッドは
        //         起動時に CoInitializeEx で初期化している。
        //         各 GetDisplayName が返す PWSTR は pwstr_to_string に渡し、
        //         解放まで一括して安全に処理する。
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
                .map_err(|e| {
                    AppError::PathNotFound(format!("Failed to parse shell path: {}", e))
                })?;

            let enum_items: IEnumShellItems =
                item.BindToHandler(None, &BHID_EnumItems).map_err(|e| {
                    AppError::Io(std::io::Error::other(format!(
                        "Failed to bind to enum handler: {}",
                        e
                    )))
                })?;

            let mut items = Vec::new();
            let mut child_item = [None; 1];
            let mut fetched = 0;

            while enum_items.Next(&mut child_item, Some(&mut fetched)).is_ok() && fetched == 1 {
                if let Some(ref child) = child_item[0] {
                    // SAFETY: GetDisplayName が成功した場合、返る PWSTR は CoTaskMemAlloc
                    //         確保の null 終端 UTF-16 文字列。失敗時は null()。
                    //         pwstr_to_string が null チェック・変換・解放を担う。
                    let name = pwstr_to_string(
                        child
                            .GetDisplayName(SIGDN_NORMALDISPLAY)
                            .unwrap_or(windows::core::PWSTR::null()),
                    );

                    // SAFETY: 上記 name と同じ条件（解析名用の SIGDN_DESKTOPABSOLUTEPARSING）。
                    let parsing_name = pwstr_to_string(
                        child
                            .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
                            .unwrap_or(windows::core::PWSTR::null()),
                    );

                    let mut sfgao = SFGAO_FLAGS(0);
                    if let Ok(attrs) = child.GetAttributes(SFGAO_FLAGS(0xFFFFFFFF)) {
                        sfgao = attrs;
                    }

                    // 0x20000000 は SFGAO_FOLDER
                    let file_type = if (sfgao.0 & 0x20000000) != 0 {
                        FileType::Directory // ナビゲーション対応のためディレクトリとして扱う
                    } else {
                        FileType::ShellNamespace
                    };

                    items.push(FileItem::new(
                        name,
                        PathBuf::from(parsing_name),
                        file_type,
                        0,
                        None,
                        sfgao.0,
                    ));
                }
            }

            sink.push_batch(items);
            Ok(())
        }
    }

    fn exists(&self, path: &Path) -> bool {
        let path_str = path.to_string_lossy();
        let wide_path: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide_path` は null 終端 UTF-16 文字列。
        //         SHCreateItemFromParsingName は COM 初期化済みスレッドで呼ぶ必要があり、
        //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
        unsafe {
            let res: windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None);
            res.is_ok()
        }
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        Some(self)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        let path_str = path.to_string_lossy();
        let wide_path: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

        // SAFETY: `wide_path` は null 終端 UTF-16 文字列。
        //         SHCreateItemFromParsingName は COM 初期化済みスレッドで呼ぶ必要があり、
        //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
                .map_err(|e| {
                    AppError::PathNotFound(format!("Failed to parse shell path: {}", e))
                })?;

            let name = self.get_display_name_of_item(&item).unwrap_or_default();

            let mut sfgao = SFGAO_FLAGS(0);
            if let Ok(attrs) = item.GetAttributes(SFGAO_FLAGS(0xFFFFFFFF)) {
                sfgao = attrs;
            }

            let file_type = if (sfgao.0 & 0x20000000) != 0 {
                FileType::Directory
            } else {
                FileType::ShellNamespace
            };

            Ok(FileItem::new(
                name,
                path.to_path_buf(),
                file_type,
                0,
                None,
                sfgao.0,
            ))
        }
    }

    fn get_display_name(&self, path: &Path) -> Option<String> {
        let path_str = path.to_string_lossy();
        let wide_path: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide_path` は null 終端 UTF-16 文字列。
        //         SHCreateItemFromParsingName は COM 初期化済みスレッドで呼ぶ必要があり、
        //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
        unsafe {
            let item: IShellItem =
                match SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None) {
                    Ok(item) => item,
                    Err(_) => return None,
                };
            self.get_display_name_of_item(&item)
        }
    }
}

impl ShellFileSystem {
    /// IShellItem から表示名を取得して String に変換する。
    ///
    /// # Safety
    /// `item` は有効な IShellItem COM オブジェクトでなければならない。
    /// COM は初期化済みでなければならない。
    unsafe fn get_display_name_of_item(&self, item: &IShellItem) -> Option<String> {
        // SAFETY: item は有効な IShellItem COM オブジェクト。GetDisplayName が返す PWSTR は
        //         CoTaskMemAlloc 確保の null 終端 UTF-16 文字列（失敗時は null()）。
        let pswz_name = unsafe {
            item.GetDisplayName(SIGDN_NORMALDISPLAY)
                .unwrap_or(windows::core::PWSTR::null())
        };
        if pswz_name.is_null() {
            return None;
        }
        // SAFETY: pswz_name が非 null であることを確認済み。CoTaskMemAlloc 確保の
        //         null 終端 UTF-16 文字列なので、pwstr_to_string に渡して安全に変換・解放する。
        Some(unsafe { pwstr_to_string(pswz_name) })
    }

    fn shell_execute(
        &self,
        path: &Path,
        verb: Option<windows::core::PCWSTR>,
        window: Option<isize>,
        show_cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
    ) -> Result<(), AppError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::core::PCWSTR;

        let path_str = path.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = window.map(|w| HWND(w as *mut _));

        // SAFETY: `path_wide` は null 終端 UTF-16 文字列。verb が Some の場合も
        //         `windows::core::w!()` マクロで生成した static な null 終端文字列。
        //         ShellExecuteW は COM 初期化済みスレッドで呼ぶ必要があり、
        //         本アプリのメインスレッドは起動時に CoInitializeEx で初期化している。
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
}

impl ShellActionFileSystem for ShellFileSystem {
    fn execute(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        self.shell_execute(
            path,
            None,
            window,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    }

    fn edit(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        self.shell_execute(
            path,
            Some(windows::core::w!("edit")),
            window,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
        )
    }

    fn show_properties(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        self.shell_execute(
            path,
            Some(windows::core::w!("properties")),
            window,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
        )
    }

    fn restore_items(&self, paths: &[PathBuf], window: Option<isize>) -> Result<(), AppError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::{BHID_SFUIObject, CMINVOKECOMMANDINFO, IContextMenu};
        use windows::core::PCSTR;

        let hwnd = window
            .map(|w| HWND(w as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));

        for path in paths {
            let path_str = path.to_string_lossy();
            let wide_path: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

            // SAFETY: `wide_path` は null 終端 UTF-16 文字列。
            //         SHCreateItemFromParsingName, BindToHandler, InvokeCommand は
            //         COM 初期化済みスレッドで呼ぶ必要があり、本アプリのメインスレッドは
            //         起動時に CoInitializeEx で初期化している。
            //         `verb` は静的な null 終端バイト列（b"undelete\0"）なので有効。
            unsafe {
                let item: IShellItem =
                    SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None).map_err(|e| {
                        AppError::PathNotFound(format!("Failed to parse shell path: {}", e))
                    })?;

                let ctx_menu: IContextMenu =
                    item.BindToHandler(None, &BHID_SFUIObject).map_err(|e| {
                        AppError::Io(std::io::Error::other(format!(
                            "Failed to get IContextMenu: {}",
                            e
                        )))
                    })?;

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
                })?;
            }
        }

        Ok(())
    }
}
