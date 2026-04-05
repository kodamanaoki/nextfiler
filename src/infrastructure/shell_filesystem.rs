use crate::domain::{
    error::AppError,
    file_system::{FileItem, FileSystem, FileType, ShellActionFileSystem},
};
use std::path::{Path, PathBuf};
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

impl FileSystem for ShellFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let path_str = path.to_string_lossy();
        let wide_path: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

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
                    // Get Display Name
                    let pswz_name = child
                        .GetDisplayName(SIGDN_NORMALDISPLAY)
                        .unwrap_or(windows::core::PWSTR::null());
                    let name = if !pswz_name.is_null() {
                        let mut len = 0;
                        while *pswz_name.0.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(pswz_name.0, len);
                        let s = String::from_utf16_lossy(slice);
                        windows::Win32::System::Com::CoTaskMemFree(Some(pswz_name.0 as *const _));
                        s
                    } else {
                        String::new()
                    };

                    // Get Parsing Name
                    let pswz_parsing = child
                        .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
                        .unwrap_or(windows::core::PWSTR::null());
                    let parsing_name = if !pswz_parsing.is_null() {
                        let mut len = 0;
                        while *pswz_parsing.0.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(pswz_parsing.0, len);
                        let s = String::from_utf16_lossy(slice);
                        windows::Win32::System::Com::CoTaskMemFree(Some(
                            pswz_parsing.0 as *const _,
                        ));
                        s
                    } else {
                        String::new()
                    };

                    // Get Attributes
                    let mut sfgao = SFGAO_FLAGS(0);
                    if let Ok(attrs) = child.GetAttributes(SFGAO_FLAGS(0xFFFFFFFF)) {
                        sfgao = attrs;
                    }

                    // 0x20000000 is SFGAO_FOLDER
                    let file_type = if (sfgao.0 & 0x20000000) != 0 {
                        FileType::Directory // Treated as directory to support navigation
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

            Ok(items)
        }
    }

    fn exists(&self, path: &Path) -> bool {
        let path_str = path.to_string_lossy();
        let wide_path: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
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
        unsafe {
            let item: IShellItem =
                match SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None) {
                    Ok(item) => item,
                    Err(_) => return None,
                };
            self.get_display_name_of_item(&item)
        }
    }

    fn fs_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

impl ShellFileSystem {
    unsafe fn get_display_name_of_item(&self, item: &IShellItem) -> Option<String> {
        let pswz_name = unsafe {
            item.GetDisplayName(SIGDN_NORMALDISPLAY)
                .unwrap_or(windows::core::PWSTR::null())
        };
        if !pswz_name.is_null() {
            let mut len = 0;
            unsafe {
                while *pswz_name.0.add(len) != 0 {
                    len += 1;
                }
            }
            let slice = unsafe { std::slice::from_raw_parts(pswz_name.0, len) };
            let s = String::from_utf16_lossy(slice);
            unsafe {
                windows::Win32::System::Com::CoTaskMemFree(Some(pswz_name.0 as *const _));
            }
            Some(s)
        } else {
            None
        }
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
