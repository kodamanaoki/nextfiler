//! 選択ローカルパス群からシェル製オブジェクト（`IDataObject` / `IContextMenu` 等）を得る共有ヘルパー。
//! 対象の親フォルダーが揃っているかで 2 つの経路を使い分ける。
//!
//! - [`shell_ui_object_of`]（**同一フォルダー内前提**）: 親フォルダーの `IShellFolder` へバインドし、
//!   子（単一階層）の相対 PIDL 群を `GetUIObjectOf` へ渡す Explorer と同じ手順。ファイルマネージャの
//!   ドラッグ元・右クリック対象は常にアクティブペインの現在ディレクトリ＝単一の親フォルダーのため、
//!   ドラッグ元（#589, [`super::drag_source`]）とシェルコンテキストメニュー（#797,
//!   [`super::shell_context_menu`]）がこれを共有する。
//! - [`shell_data_object_of`]（**親が揃っていなくてよい**）: 絶対 PIDL 群から `IShellItemArray` を作り
//!   `BindToHandler(BHID_DataObject)` でデータオブジェクトを得る。`pinned://` 一覧のように別々の親の
//!   項目を複数選択し得るクリップボード投入（#872, [`super::clipboard`]）が使う。
//!
//! 逆方向（データオブジェクト → パス群）の [`hdrop_paths`] もここに置く。外部ドロップ
//! （#588, [`super::external_drop_target`]）とクリップボードからの貼り付け（#873,
//! [`super::clipboard`]）が同じ抽出を使う。

use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IBindCtx, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DragQueryFileW, HDROP, ILCreateFromPathW, ILFree, IShellFolder,
    SHCreateShellItemArrayFromIDLists, SHGetDesktopFolder,
};
use windows::core::{Interface, PCWSTR};

/// `IDataObject` から `CF_HDROP` のローカルパス群を取り出す。非ファイルドラッグや取得失敗は空。
///
/// 外部ドロップ（#588）とクリップボードからの貼り付け（#873）が共有する。どちらも入口が
/// `IDataObject`（前者は `IDropTarget::DragEnter` の引数、後者は `OleGetClipboard` の戻り）と
/// いうだけで、以降の扱いは同じ。
///
/// # Safety
///
/// COM 初期化済みスレッド（本アプリのメイン UI スレッド）から呼ぶこと。
pub(crate) unsafe fn hdrop_paths(data: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&fmt) else {
            return Vec::new();
        };
        let paths = paths_from_hdrop(HDROP(medium.u.hGlobal.0));
        ReleaseStgMedium(&mut medium);
        paths
    }
}

/// `HDROP`（`DROPFILES` ヘッダ＋NUL 区切り・二重 NUL 終端のパス列）からパス群を取り出す。
///
/// [`hdrop_paths`] から解放責務（`GetData` / `ReleaseStgMedium`）を除いた解析部分。長さは項目ごとに
/// `DragQueryFileW` へ問い合わせて確保するため、`MAX_PATH` 超のパスも切り詰めない。
///
/// # Safety
///
/// `hdrop` は有効な `DROPFILES` バッファ（`GetData` の戻り、または `GlobalAlloc` で組んだもの）を
/// 指すこと。本関数は解放しない。
pub(crate) unsafe fn paths_from_hdrop(hdrop: HDROP) -> Vec<PathBuf> {
    unsafe {
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let written = DragQueryFileW(hdrop, i, Some(&mut buf));
            // `String` を経由しない。Explorer が渡してくる名前は妥当な UTF-16 とは限らず、
            // U+FFFD へ落ちたパスは実在しないものになる（#1563）。
            paths.push(PathBuf::from(std::ffi::OsString::from_wide(
                &buf[..written as usize],
            )));
        }
        paths
    }
}

/// ワイド文字列（NUL 終端）へ変換する。
pub(crate) fn to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

/// 選択ローカルパス群から、**親フォルダーが揃っていなくても** シェル製 `IDataObject` を作る（#872）。
///
/// 各パスの**絶対** PIDL から `SHCreateShellItemArrayFromIDLists` で `IShellItemArray` を作り、
/// `BindToHandler(BHID_DataObject)` でデータオブジェクトを得る。単一の親へバインドする
/// [`shell_ui_object_of`] と違い、`pinned://` 一覧のように別々の親にあるピンを複数選択した場合でも
/// 1 つのデータオブジェクトへまとめられる。全パスが同一親のときも同じ結果（`CF_HDROP` /
/// `Shell IDList Array` を備えたシェル標準のデータオブジェクト）になるため、クリップボード投入は
/// こちらを使う（ドラッグ元 [`super::drag_source`] は Explorer と同一手順を保つため従来どおり
/// [`shell_ui_object_of`]）。失敗時 `None`。
///
/// なお `SHCreateDataObject` に `pidlFolder = NULL` と絶対 PIDL を渡す形は使えない。`apidl` は
/// `pidlFolder` からの**相対** PIDL 前提のため、エラーにはならないがファイル形式を一切持たない
/// 空のデータオブジェクトができてしまう（実測: クリップボードに `CF_HDROP` が載らない）。
///
/// # Safety
///
/// COM 初期化済みスレッド（本アプリのメイン UI スレッド）から呼ぶこと。
pub(crate) unsafe fn shell_data_object_of(paths: &[PathBuf]) -> Option<IDataObject> {
    if paths.is_empty() {
        return None;
    }
    unsafe {
        // 絶対 PIDL を集める。1 つでも作れなければ全部解放して諦める。
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        let mut ok = true;
        for p in paths {
            let wide = to_wide(p.as_os_str());
            let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
            if pidl.is_null() {
                ok = false;
                break;
            }
            pidls.push(pidl);
        }

        let result = if ok {
            let apidl: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
            SHCreateShellItemArrayFromIDLists(&apidl)
                .ok()
                .and_then(|a| {
                    a.BindToHandler::<Option<&IBindCtx>, IDataObject>(None, &BHID_DataObject)
                        .ok()
                })
        } else {
            None
        };
        for pidl in pidls {
            ILFree(Some(pidl as *const _));
        }
        result
    }
}

/// 選択ローカルパス群（同一フォルダー内前提）から、その親フォルダーの `IShellFolder` 経由で
/// 子 PIDL 群に対するシェル UI オブジェクト `T`（`IDataObject` / `IContextMenu` 等）を取得する。
/// 失敗時 `None`。
///
/// # Safety
///
/// COM 初期化済みスレッド（本アプリのメイン UI スレッド）から呼ぶこと。`SHGetDesktopFolder` /
/// `BindToObject` / `ParseDisplayName` / `GetUIObjectOf` は COM を要求する。
pub(crate) unsafe fn shell_ui_object_of<T: Interface>(paths: &[PathBuf]) -> Option<T> {
    let parent = paths.first()?.parent()?;
    // 本手順は「単一の親フォルダーへバインドし子は basename で解決する」前提のため、選択が複数の親に
    // またがる場合（例: pinned:// の別々の親のピンを複数選択）は成立しない。先頭親に同名項目が
    // あると選択外の項目へ解決され得るため、全パスが同一親であることを検証し、外れたら `None`。
    if !paths.iter().all(|p| p.parent() == Some(parent)) {
        return None;
    }
    let parent_wide = to_wide(parent.as_os_str());
    unsafe {
        let desktop = SHGetDesktopFolder().ok()?;
        let parent_pidl = ILCreateFromPathW(PCWSTR(parent_wide.as_ptr()));
        if parent_pidl.is_null() {
            return None;
        }
        let bound = desktop.BindToObject::<_, IShellFolder>(parent_pidl, None);
        ILFree(Some(parent_pidl));
        let psf = bound.ok()?;

        // 子（ファイル名・単一階層）の相対 PIDL を集める。
        let mut child_pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        let mut ok = true;
        for p in paths {
            let Some(name) = p.file_name() else {
                ok = false;
                break;
            };
            let name_wide = to_wide(name);
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            let r = psf.ParseDisplayName(
                HWND(std::ptr::null_mut()),
                None,
                PCWSTR(name_wide.as_ptr()),
                None,
                &mut pidl,
                std::ptr::null_mut(),
            );
            if r.is_err() || pidl.is_null() {
                ok = false;
                break;
            }
            child_pidls.push(pidl);
        }

        let result = if ok && !child_pidls.is_empty() {
            let apidl: Vec<*const ITEMIDLIST> =
                child_pidls.iter().map(|p| *p as *const _).collect();
            psf.GetUIObjectOf::<T>(HWND(std::ptr::null_mut()), &apidl, None)
                .ok()
        } else {
            None
        };
        for pidl in child_pidls {
            ILFree(Some(pidl as *const _));
        }
        result
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::mem::ManuallyDrop;
    use windows::Win32::Foundation::{
        DV_E_FORMATETC, E_FAIL, E_NOTIMPL, GlobalFree, HGLOBAL, POINT,
    };
    use windows::Win32::System::Com::{
        IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Shell::DROPFILES;
    use windows::core::{BOOL, HRESULT, Ref, Result as WinResult, implement};

    /// `DROPFILES` ヘッダ＋パス列（NUL 区切り・末尾は空文字列で終端＝二重 NUL）のバイト列を組む。
    /// `wide=false` のときは `fWide=FALSE` の ANSI 列にする（`DragQueryFileW` はヘッダのこのフラグを
    /// 見て解釈を切り替えるため、非 Explorer ソースが送る ANSI も同じ経路で扱える）。
    fn dropfiles_bytes(paths: &[&str], wide: bool) -> Vec<u8> {
        let header = DROPFILES {
            pFiles: std::mem::size_of::<DROPFILES>() as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: BOOL(0),
            fWide: BOOL(i32::from(wide)),
        };
        let mut buf = Vec::new();
        buf.extend_from_slice(unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(&header).cast::<u8>(),
                std::mem::size_of::<DROPFILES>(),
            )
        });
        if wide {
            let mut list: Vec<u16> = Vec::new();
            for p in paths {
                list.extend(p.encode_utf16());
                list.push(0);
            }
            list.push(0);
            for unit in list {
                buf.extend_from_slice(&unit.to_le_bytes());
            }
        } else {
            for p in paths {
                buf.extend_from_slice(p.as_bytes());
                buf.push(0);
            }
            buf.push(0);
        }
        buf
    }

    /// バイト列を `HGLOBAL` へ載せる。所有権は呼び出し側。
    unsafe fn alloc_hglobal(bytes: &[u8]) -> HGLOBAL {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).expect("GlobalAlloc");
            let p = GlobalLock(h).cast::<u8>();
            assert!(!p.is_null(), "GlobalLock");
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            h
        }
    }

    /// `DROPFILES` バッファを載せた `HGLOBAL` を保持し、`Drop` で解放する。
    struct HDropBuffer(HGLOBAL);

    impl HDropBuffer {
        fn new(paths: &[&str], wide: bool) -> Self {
            Self(unsafe { alloc_hglobal(&dropfiles_bytes(paths, wide)) })
        }

        fn hdrop(&self) -> HDROP {
            HDROP(self.0.0)
        }
    }

    impl Drop for HDropBuffer {
        fn drop(&mut self) {
            unsafe {
                let _ = GlobalFree(Some(self.0));
            }
        }
    }

    /// ワイド文字の `DROPFILES` を組んで解析し、文字列として取り出す。
    fn parse_wide(paths: &[&str]) -> Vec<String> {
        let buf = HDropBuffer::new(paths, true);
        unsafe { paths_from_hdrop(buf.hdrop()) }
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn single_path_is_extracted() {
        assert_eq!(parse_wide(&[r"C:\dir\file.txt"]), vec![r"C:\dir\file.txt"]);
    }

    #[test]
    fn multiple_paths_keep_order_and_spaces() {
        // Explorer からの複数選択ドロップ。区切りは NUL なので空白入りパスも 1 項目のまま。
        let input = [
            r"C:\dir\a.txt",
            r"C:\dir\b b\c.txt",
            r"\\server\share\d.txt",
        ];
        assert_eq!(parse_wide(&input), input.to_vec());
    }

    #[test]
    fn unicode_paths_survive_including_surrogate_pairs() {
        // 日本語（BMP）とサロゲートペア（絵文字・UTF-16 で 2 単位）が混ざっても、長さ問い合わせは
        // UTF-16 単位数で返るためバッファ確保が破綻しない。
        let input = [r"C:\フォルダー\日本語ファイル.txt", r"C:\dir\🐈🗂️.txt"];
        assert_eq!(parse_wide(&input), input.to_vec());
    }

    #[test]
    fn empty_list_yields_no_paths() {
        // 非ファイルドラッグでも `CF_HDROP` 自体は空で載り得る。
        assert!(parse_wide(&[]).is_empty());
    }

    #[test]
    fn long_path_is_not_truncated() {
        // 長さは項目ごとに問い合わせて確保するため、MAX_PATH(260) 超でも切れない。
        let long = format!(r"\\?\C:\{}\file.txt", "a".repeat(300));
        assert_eq!(parse_wide(&[&long]), vec![long.clone()]);
        assert!(long.len() > 260);
    }

    #[test]
    fn ansi_list_is_decoded() {
        // `fWide=FALSE` のソース（ANSI）でも `DragQueryFileW` がワイドへ変換して返す。
        let buf = HDropBuffer::new(&[r"C:\dir\a.txt", r"C:\dir\b.txt"], false);
        let paths = unsafe { paths_from_hdrop(buf.hdrop()) };
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\dir\a.txt"),
                PathBuf::from(r"C:\dir\b.txt")
            ]
        );
    }

    /// `CF_HDROP` を供給するテスト用データオブジェクト。`paths` が `None` なら `CF_HDROP` を持たない
    /// ドラッグ（テキスト等）を模す。`GetData` は規約どおり呼び出しごとに新しい `HGLOBAL` を返し、
    /// 所有権は受領側（`ReleaseStgMedium`）へ渡す。貼り付けの完了処理のテスト（#1433）も使う。
    #[implement(IDataObject)]
    pub(crate) struct HdropDataObject {
        pub(crate) paths: Option<Vec<String>>,
    }

    impl IDataObject_Impl for HdropDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
            let f = unsafe { &*pformatetcin };
            let Some(paths) = self.paths.as_ref() else {
                return Err(DV_E_FORMATETC.into());
            };
            if f.cfFormat != CF_HDROP.0 || f.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
                return Err(DV_E_FORMATETC.into());
            }
            let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
            let bytes = dropfiles_bytes(&refs, true);
            let h = unsafe { alloc_hglobal(&bytes) };
            if h.is_invalid() {
                return Err(E_FAIL.into());
            }
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }

        fn GetDataHere(&self, _f: *const FORMATETC, _m: *mut STGMEDIUM) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn QueryGetData(&self, _f: *const FORMATETC) -> HRESULT {
            E_NOTIMPL
        }

        fn GetCanonicalFormatEtc(&self, _i: *const FORMATETC, _o: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }

        fn SetData(
            &self,
            _f: *const FORMATETC,
            _m: *const STGMEDIUM,
            _release: BOOL,
        ) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumFormatEtc(&self, _dir: u32) -> WinResult<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }

        fn DAdvise(
            &self,
            _f: *const FORMATETC,
            _advf: u32,
            _sink: Ref<IAdviseSink>,
        ) -> WinResult<u32> {
            Err(E_NOTIMPL.into())
        }

        fn DUnadvise(&self, _conn: u32) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
            Err(E_NOTIMPL.into())
        }
    }

    #[test]
    fn hdrop_paths_reads_cf_hdrop_from_data_object() {
        let data: IDataObject = HdropDataObject {
            paths: Some(vec![r"C:\dir\a.txt".into(), r"C:\dir\b.txt".into()]),
        }
        .into();
        assert_eq!(
            unsafe { hdrop_paths(&data) },
            vec![
                PathBuf::from(r"C:\dir\a.txt"),
                PathBuf::from(r"C:\dir\b.txt")
            ]
        );
    }

    #[test]
    fn hdrop_paths_is_empty_without_cf_hdrop() {
        // テキストのみのドラッグ等。`GetData` の失敗は「パス無し」として扱い、呼び出し側の
        // ドロップ判定（`external_drop_effect_at`）が不可を返す。
        let data: IDataObject = HdropDataObject { paths: None }.into();
        assert!(unsafe { hdrop_paths(&data) }.is_empty());
    }

    #[test]
    fn hdrop_paths_can_be_read_repeatedly() {
        // `GetData` は毎回新しいコピーを渡し `ReleaseStgMedium` で解放される契約。使い回しの
        // データオブジェクト（`DragEnter` と `Drop` で 2 回引く）でも 2 回目が空にならない。
        let data: IDataObject = HdropDataObject {
            paths: Some(vec![r"C:\dir\a.txt".into()]),
        }
        .into();
        let first = unsafe { hdrop_paths(&data) };
        let second = unsafe { hdrop_paths(&data) };
        assert_eq!(first, second);
        assert_eq!(first, vec![PathBuf::from(r"C:\dir\a.txt")]);
    }
}
