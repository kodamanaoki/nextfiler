#![warn(clippy::undocumented_unsafe_blocks)]

use crate::domain::{
    error::AppError,
    file_system::{
        FileItem, FileSystem, FileType, ListingSink, SearchableFileSystem, ShellActionFileSystem,
    },
    virtual_path::{SearchQuery, is_recycle_bin_root_parsing_name},
};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::SystemServices::{
    SFGAO_COMPRESSED, SFGAO_ENCRYPTED, SFGAO_FLAGS, SFGAO_FOLDER, SFGAO_HIDDEN, SFGAO_SYSTEM,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEFORUI,
};
use windows::core::PCWSTR;

/// `IShellItem::GetAttributes` へ渡すマスク。**この FS が実際に消費するビットだけ**を要求する。
///
/// 全ビット（`0xFFFFFFFF`）を要求してはならない。`SFGAO_VALIDATE` のようにシェルのキャッシュを
/// 無効化する問い合わせビットや、`SFGAO_HASSUBFOLDER` のように解決が高価なビットが混ざるうえ、
/// `GetAttributes` は**マスクに含めたビットしか返さない**ため、マスクを広げること自体が
/// 「使わないビットが `attributes` に紛れ込む」経路になる（#1564）。
const SFGAO_QUERY_MASK: u32 =
    SFGAO_FOLDER.0 | SFGAO_HIDDEN.0 | SFGAO_SYSTEM.0 | SFGAO_ENCRYPTED.0 | SFGAO_COMPRESSED.0;

/// シェルの `SFGAO_*` を [`FileItem::attributes`](crate::domain::file_system::FileItem::attributes)
/// の契約である `FILE_ATTRIBUTE_*` へ写す（#1564）。
///
/// **両者はビット値が衝突している**。`SFGAO_CANMOVE == 0x2` は `FILE_ATTRIBUTE_HIDDEN == 0x2` と
/// 同じ値で、ごみ箱の項目は全件が「移動可能」＝ `0x2` が立つ。SFGAO を生のまま `attributes` へ
/// 入れると `FileItem::is_hidden()` が全件 true になり、隠しファイル非表示（#835）のフィルタで
/// 一覧が丸ごと消える。これがごみ箱が常に 0 項目だった原因。
///
/// **同名・同義に見えても、意味が違うものは写さない。** 写さないと決めたもの:
///
/// - `SFGAO_LINK`（`.lnk` ショートカット）は `FILE_ATTRIBUTE_REPARSE_POINT` ではない。写すと
///   再帰走査の reparse ガード（#1402）が誤爆する。
/// - `SFGAO_READONLY` は `FILE_ATTRIBUTE_READONLY` ではない。シェルの契約では、フォルダーに
///   対する `SFGAO_READONLY` は「その中に新規項目を作れない」という名前空間上の能力であり、
///   Microsoft のドキュメントも両者を混同しないよう明記している。写すと実体が読み取り専用で
///   ない項目まで属性欄（`PreviewController::attributes_text`）に「読み取り専用」と出る。
///   シェル項目の実ファイル属性が要るようになったら `PKEY_FileAttributes` から取る。
fn sfgao_to_file_attributes(sfgao: u32) -> u32 {
    const PAIRS: [(
        SFGAO_FLAGS,
        windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
    ); 5] = [
        (SFGAO_FOLDER, FILE_ATTRIBUTE_DIRECTORY),
        (SFGAO_HIDDEN, FILE_ATTRIBUTE_HIDDEN),
        (SFGAO_SYSTEM, FILE_ATTRIBUTE_SYSTEM),
        (SFGAO_ENCRYPTED, FILE_ATTRIBUTE_ENCRYPTED),
        (SFGAO_COMPRESSED, FILE_ATTRIBUTE_COMPRESSED),
    ];

    PAIRS.iter().fold(0, |attrs, (src, dest)| {
        if sfgao & src.0 != 0 {
            attrs | dest.0
        } else {
            attrs
        }
    })
}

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
        //         COM 初期化済みスレッドで呼ぶ必要がある。列挙はジョブのワーカースレッドで
        //         走るが、そこは `ComScope` で STA 初期化済み（`JobManager` が各スレッドで
        //         取得する）。UI スレッドから直接呼ばれる場合も起動時に初期化済み。
        //         各 GetDisplayName が返す PWSTR は pwstr_to_string に渡し、
        //         解放まで一括して安全に処理する。
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
                .map_err(|e| {
                    AppError::PathNotFound(format!("Failed to parse shell path: {}", e))
                })?;

            // 列挙ハンドラへバインドできない項目がある（#1572）。**`BHID_SFObject` →
            // `IShellFolder::EnumObjects` へ切り替えても結果は変わらない**——デスクトップ配下
            // 120 件超で両経路の可否と件数が完全に一致し、片方だけ通る名前空間は 1 件も
            // 無かった（実測 2026-08-12）。だから第 2 経路は持たず、ここで非対応と決める。
            //
            // 生の COM メッセージは利用者の次の一手にならないので `AppError::Io` では包まず、
            // 表示名だけを載せた `ShellEnumUnsupported`（トースト）にする。HRESULT は診断用に
            // ログへ残す。
            let enum_items: IEnumShellItems =
                item.BindToHandler(None, &BHID_EnumItems).map_err(|e| {
                    log::warn!(
                        "BindToHandler(BHID_EnumItems) failed for {}: {} (0x{:08X})",
                        path_str,
                        e.message(),
                        e.code().0
                    );
                    AppError::ShellEnumUnsupported(
                        self.get_display_name_of_item(&item)
                            .unwrap_or_else(|| path_str.to_string()),
                    )
                })?;

            let mut items = Vec::new();
            let mut child_item = [None; 1];
            let mut fetched = 0;

            while enum_items.Next(&mut child_item, Some(&mut fetched)).is_ok() && fetched == 1 {
                if let Some(ref child) = child_item[0] {
                    // ごみ箱の項目は `SIGDN_NORMALDISPLAY` が**削除前のフルパス**を返す（実測）。
                    // 名前列に出したいのはファイル名だけなので `SIGDN_PARENTRELATIVEFORUI` を使う。
                    // PC 等の他の名前空間では両者が同じ文字列（`Local Disk (C:)`）になることを
                    // 実測で確認済み。返さない名前空間に備えて `SIGDN_NORMALDISPLAY` へ落とす。
                    //
                    // SAFETY: GetDisplayName が成功した場合、返る PWSTR は CoTaskMemAlloc
                    //         確保の null 終端 UTF-16 文字列。失敗時は null()。
                    //         pwstr_to_string が null チェック・変換・解放を担う。
                    let name = pwstr_to_string(
                        child
                            .GetDisplayName(SIGDN_PARENTRELATIVEFORUI)
                            .or_else(|_| child.GetDisplayName(SIGDN_NORMALDISPLAY))
                            .unwrap_or(windows::core::PWSTR::null()),
                    );

                    // SAFETY: 上記 name と同じ条件（解析名用の SIGDN_DESKTOPABSOLUTEPARSING）。
                    let parsing_name = pwstr_to_string(
                        child
                            .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
                            .unwrap_or(windows::core::PWSTR::null()),
                    );

                    let mut sfgao = SFGAO_FLAGS(0);
                    if let Ok(attrs) = child.GetAttributes(SFGAO_FLAGS(SFGAO_QUERY_MASK)) {
                        sfgao = attrs;
                    }

                    let file_type = if (sfgao.0 & SFGAO_FOLDER.0) != 0 {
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
                        // `FileItem::attributes` の契約は FILE_ATTRIBUTE_* なので必ず変換する。
                        // SFGAO を生で入れると `SFGAO_CANMOVE`(0x2) が隠し扱いになる（#1564）。
                        sfgao_to_file_attributes(sfgao.0),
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

    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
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
            if let Ok(attrs) = item.GetAttributes(SFGAO_FLAGS(SFGAO_QUERY_MASK)) {
                sfgao = attrs;
            }

            let file_type = if (sfgao.0 & SFGAO_FOLDER.0) != 0 {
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
                // `list_directory` と同じ理由で FILE_ATTRIBUTE_* へ変換する（#1564）。
                sfgao_to_file_attributes(sfgao.0),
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

/// ごみ箱を基点にした検索（#1586）。
///
/// この FS が引き受けるのは**ごみ箱だけ**で、他のシェル名前空間（PC / ネットワーク /
/// コントロールパネル）は従来どおり「この場所では検索できません」のまま。ごみ箱を特別扱い
/// するのは、そこが**シェルを通してしか元の名前を見られない唯一の場所**だから——実体は
/// `C:\$Recycle.Bin\…\$R0AK2OO.txt` のような難読名で、ローカル FS で走査しても目的の
/// ファイルは名前で見つけられない（#1564 の実測表）。
///
/// # なぜ再帰せず平坦に列挙するのか
///
/// **復元できる単位はごみ箱直下の項目だけ**（`undelete` verb は削除された 1 エントリに
/// 対する操作で、その中身のファイルには存在しない）。削除されたフォルダーの中まで降りると
/// 「一覧に出るのに戻せない」項目が並び、#1326 が潰した「押せるのに実らない」状態を
/// 作り直すことになる。Explorer のごみ箱の検索も平坦。
impl SearchableFileSystem for ShellFileSystem {
    /// **ごみ箱そのもの**を基点とし、かつ**平坦な列挙だけで答えを出せる条件**のときだけ真。
    ///
    /// 配下（`::{645FF040-…}\DeletedFolder`）は引き受けない。**この形は現状どこからも作られず
    /// シェルも解決しない**（#1604 の実測。`the_shell_does_not_resolve_a_path_below_the_bin`）
    /// が、引き受けないのは形の話ではなく**復元できる単位がごみ箱直下だけ**だから——
    /// `undelete` verb を持つのは直下のエントリで、削除されたフォルダーの中身は個別に戻せない。
    /// 将来シェルが配下の解析名を返すようになっても、ここが素通しなら「一覧に出るのに戻せない」
    /// 項目を並べることになる（PR#1603 のレビュー指摘）。判定は
    /// [`is_recycle_bin_root_parsing_name`] に集約する。
    ///
    /// 引き受けない条件と、その理由:
    ///
    /// - `content:` — シェル項目に読み取り経路（`open_read`）が無い。
    /// - `after:`（`modified_since`）— シェルの列挙は更新日時を返さない（`last_modified` は
    ///   常に `None`, #1564 の残件）。[`SearchMatcher`](crate::domain::virtual_path::SearchMatcher)
    ///   は「更新日時が取れない項目は条件を満たすと確認できない」として除外するので、
    ///   引き受けると**黙って 0 件**になる。条件を落とさず、使えないことを伝える側に倒す。
    /// - `empty:folders` — 「実質空」は配下の再帰的な構成を見ないと決まらない。
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        if !is_recycle_bin_root_parsing_name(&base.to_string_lossy()) {
            return false;
        }
        query.content.is_empty() && query.modified_since.is_none() && !query.empty_folders
    }

    /// ごみ箱を 1 段だけ列挙して sink へ流す。
    ///
    /// 条件の照合は呼び出し元（`SearchFileSystem` の `FilteringSink`）が
    /// [`SearchMatcher`](crate::domain::virtual_path::SearchMatcher) で行う契約なので、ここは
    /// 絞らずそのまま渡す。`list_directory` と同じ 1 回のバッチで返る（実測 3300 件超で
    /// 0.3 秒, #1564）。
    fn search(
        &self,
        base: &Path,
        _query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.list_directory(base, sink, cancel)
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
        // `properties` verb は `ShellExecuteW` では起動できない（`SE_ERR_NOASSOC`, #1514）。
        // 実体はローカル FS と共有する。あちらは解析名を PIDL に解決してから
        // `ShellExecuteEx` + `SEE_MASK_INVOKEIDLIST` で開くので、ここのパス形
        // （`SIGDN_DESKTOPABSOLUTEPARSING` の解析名）のまま渡してよい。
        crate::infrastructure::local_filesystem::shell_action::show_properties(path, window)
    }

    fn restore_items(&self, paths: &[PathBuf], window: Option<isize>) -> Result<(), AppError> {
        // 実体はローカル FS と共有する純粋なパスベース処理（IContextMenu の undelete verb, #563）。
        crate::infrastructure::local_filesystem::shell_action::restore_items(paths, window)
    }

    fn restore_all_items(&self, window: Option<isize>) -> Result<(), AppError> {
        // 対象はごみ箱そのもので、この FS が今どこを開いているかには依らない（#1326）。
        crate::infrastructure::local_filesystem::shell_action::restore_all_items(window)
    }

    fn empty_recycle_bin(&self, window: Option<isize>) -> Result<(), AppError> {
        crate::infrastructure::local_filesystem::shell_action::empty_recycle_bin(window)
    }

    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> Result<(), AppError> {
        // 実体はローカル FS と共有する純粋なパスベース処理（IContextMenu の delete verb, #1600）。
        crate::infrastructure::local_filesystem::shell_action::delete_recycle_bin_items(
            paths, window,
        )
    }
}

/// 実際のシェル名前空間を叩くテスト（#1572）。
///
/// この FS の列挙経路（`SHCreateItemFromParsingName` → `BindToHandler` → `Next`）は、
/// 従来ひとつもテストで踏まれていなかった。#1564 も #1572 も、実機で直接 API を叩くまで
/// 何が起きているか分からなかったのはそのため。ここで踏むのは COM の実装なので、
/// **どの Windows にもある名前空間**（PC）と、**名前空間に依存しない失敗**（通常ファイル・
/// 実在しない CLSID）だけを対象にする。
#[cfg(test)]
mod live_shell_tests {
    use super::*;
    use crate::domain::file_system::collect_directory;
    use crate::infrastructure::com_scope::ComScope;

    /// PC（`::{20D04FE0-...}`）。ドライブが 1 つも無い Windows は無いので必ず 1 件以上返る。
    const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

    /// #1572 の起票時に「列挙できない」とされていた文字列。**シェルに存在しない CLSID** で、
    /// `SHCreateItemFromParsingName` が `E_INVALIDARG` で失敗する（＝列挙ハンドラの手前で
    /// 終わる）。本物のコントロールパネルは `::{26EE0668-A00A-44D7-9371-BEB064C98683}` で、
    /// そちらは 9 件を普通に列挙できる。実在しない解析名がテスト fixture に混ざっていると、
    /// この取り違えが再発する（→ `filesystem_router.rs` の fixture コメント）。
    const NONEXISTENT_CLSID: &str = "::{26EE0668-A00A-4427-8811-D5CFC39C9E7F}";

    #[test]
    fn this_pc_enumerates_at_least_one_drive() {
        let _com = ComScope::new();
        let items = collect_directory(&ShellFileSystem::new(), Path::new(THIS_PC))
            .expect("PC は列挙できる");
        assert!(!items.is_empty(), "PC の子（ドライブ）が 1 件も返らない");
    }

    #[test]
    fn plain_file_is_reported_as_not_enumerable() {
        let _com = ComScope::new();
        // 通常ファイルは `IShellItem` としては解析できるが、列挙ハンドラへはバインドできない
        // （実測 0x80004005）。生の COM メッセージを載せた `Io` ではなく、非対応として扱う。
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("not_a_folder.txt");
        std::fs::write(&file, b"x").expect("write");

        let err =
            collect_directory(&ShellFileSystem::new(), &file).expect_err("ファイルは列挙できない");
        assert!(
            matches!(err, AppError::ShellEnumUnsupported(_)),
            "非対応として扱う（得られたのは {err:?}）"
        );
        // 文言に載るのは表示名。解析名（フルパス）をそのまま出さない。
        //
        // 拡張子まで固定してはならない。`SIGDN_NORMALDISPLAY` は Explorer の「登録されている
        // 拡張子は表示しない」設定に従うので、既知の拡張子（`.txt`）は環境によって落ちる
        // （既定は非表示、この開発機は表示）。固定するとその設定でテストが割れる。
        let AppError::ShellEnumUnsupported(name) = err else {
            unreachable!()
        };
        assert!(
            name.starts_with("not_a_folder") && !name.contains('\\'),
            "表示名が載る（得られたのは {name:?}）"
        );
    }

    #[test]
    fn nonexistent_clsid_fails_at_parse_not_at_enumeration() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let path = Path::new(NONEXISTENT_CLSID);

        assert!(!fs.exists(path), "存在しない CLSID は exists() が false");
        let err = collect_directory(&fs, path).expect_err("列挙できない");
        // 列挙ハンドラのバインド失敗（`ShellEnumUnsupported`）ではなく、解析名の解決で終わる。
        // #1572 の起票時の切り分け（「解析は成功するのにバインドだけ失敗する」）はここで否定される。
        assert!(
            matches!(err, AppError::PathNotFound(_)),
            "解析名の解決で失敗する（得られたのは {err:?}）"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `sfgao_to_file_attributes` の結果を `FileItem` に載せて隠し判定を通す。
    /// 変換を挟まず SFGAO を生で載せていた頃の挙動と比較できるようにしてある。
    fn item_with(sfgao: u32) -> FileItem {
        FileItem::new(
            "x".into(),
            PathBuf::from("x"),
            FileType::ShellNamespace,
            0,
            None,
            sfgao_to_file_attributes(sfgao),
        )
    }

    /// 開発機のごみ箱（3323 件）と PC を実際に列挙して得た SFGAO の実測値。
    /// `GetAttributes` へ `0xFFFFFFFF` を渡した生の値なので、マスクを絞る前の最悪ケースを含む。
    mod measured {
        /// ごみ箱の中のフォルダー: FILESYSTEM|FOLDER|FILESYSANCESTOR|HASPROPSHEET|CANDELETE|CANMOVE
        pub const RECYCLED_FOLDER: u32 = 0x7000_0062;
        /// ごみ箱の中のファイル: FILESYSTEM|STREAM|HASPROPSHEET|CANDELETE|CANMOVE
        pub const RECYCLED_FILE: u32 = 0x4040_0062;
        /// ごみ箱そのもの: FOLDER|DROPTARGET|HASPROPSHEET|CANRENAME|CANLINK
        pub const RECYCLE_BIN_ROOT: u32 = 0x2000_0154;
        /// PC の下の C: ドライブ
        pub const DRIVE_C: u32 = 0xF080_015D;
    }

    #[test]
    fn recycle_bin_items_are_not_hidden() {
        // #1564 の本体。SFGAO_CANMOVE(0x2) が FILE_ATTRIBUTE_HIDDEN(0x2) と同じ値なので、
        // 生の SFGAO を載せると実測 3323 件が全て隠し判定になり一覧が 0 項目になっていた。
        for (label, sfgao) in [
            ("ごみ箱内フォルダー", measured::RECYCLED_FOLDER),
            ("ごみ箱内ファイル", measured::RECYCLED_FILE),
            ("ごみ箱そのもの", measured::RECYCLE_BIN_ROOT),
            ("C: ドライブ", measured::DRIVE_C),
        ] {
            assert!(
                !item_with(sfgao).is_hidden(),
                "{label}(SFGAO=0x{sfgao:08X}) は隠しではない"
            );
        }
        // 一覧に並ぶ 2 形状は生の値だと確かに隠し扱いになる（症状の再現条件）。
        // ごみ箱そのものは CANMOVE ではなく CANLINK(0x4) を持つので、化ける先はシステム属性。
        const {
            assert!(
                measured::RECYCLED_FOLDER & 0x2 != 0 && measured::RECYCLED_FILE & 0x2 != 0,
                "ごみ箱の項目は SFGAO_CANMOVE を持つ（変換が無いと隠し扱いになる）"
            );
            assert!(
                measured::RECYCLE_BIN_ROOT & 0x2 == 0 && measured::RECYCLE_BIN_ROOT & 0x4 != 0,
                "ごみ箱そのものが持つのは CANLINK で、化ける先はシステム属性"
            );
        }
    }

    #[test]
    fn capability_bits_do_not_leak_into_attributes() {
        // SFGAO の「できること」ビットは FILE_ATTRIBUTE のどのビットにも写さない。
        for (label, sfgao) in [
            ("SFGAO_CANCOPY", 0x1_u32),
            ("SFGAO_CANMOVE", 0x2),
            ("SFGAO_CANLINK", 0x4),
            ("SFGAO_STORAGE", 0x8),
            ("SFGAO_CANRENAME", 0x10),
            ("SFGAO_CANDELETE", 0x20),
            ("SFGAO_HASPROPSHEET", 0x40),
            ("SFGAO_DROPTARGET", 0x100),
            ("SFGAO_GHOSTED", 0x8000),
            ("SFGAO_STREAM", 0x40_0000),
            ("SFGAO_FILESYSANCESTOR", 0x1000_0000),
            ("SFGAO_FILESYSTEM", 0x4000_0000),
            ("SFGAO_HASSUBFOLDER", 0x8000_0000),
        ] {
            assert_eq!(
                sfgao_to_file_attributes(sfgao),
                0,
                "{label} は属性ビットを立てない"
            );
        }
    }

    #[test]
    fn shell_link_does_not_become_a_reparse_point() {
        // SFGAO_LINK は `.lnk` ショートカットであって reparse point ではない。写すと
        // 再帰走査の reparse ガード（#1402）が誤爆する。
        const SFGAO_LINK: u32 = 0x1_0000;
        assert!(!item_with(SFGAO_LINK).is_reparse_point());
        assert_eq!(sfgao_to_file_attributes(SFGAO_LINK), 0);
    }

    #[test]
    fn shell_readonly_does_not_become_a_file_attribute() {
        // SFGAO_READONLY はフォルダーに対しては「その中に新規項目を作れない」という
        // 名前空間上の能力で、FILE_ATTRIBUTE_READONLY とは別物（シェルの契約）。
        // 写すと `PreviewController::attributes_text` が 0x1 を拾って、実体が読み取り専用で
        // ない項目まで「読み取り専用」と表示する。
        const SFGAO_READONLY_BIT: u32 = 0x4_0000;
        assert_eq!(sfgao_to_file_attributes(SFGAO_READONLY_BIT), 0);
        // 問い合わせマスクからも外れている（残っていると変換対象との等式が崩れる）。
        assert_eq!(SFGAO_QUERY_MASK & SFGAO_READONLY_BIT, 0);
    }

    #[test]
    fn attribute_bits_are_mapped_to_their_file_attribute_counterparts() {
        // 期待値は windows crate の定数ではなく生の数値で書く（両者が同じ表から来ると
        // ビットを取り違えても等式が成立してしまう）。
        assert!(item_with(SFGAO_HIDDEN.0).is_hidden(), "HIDDEN");
        assert_eq!(sfgao_to_file_attributes(SFGAO_SYSTEM.0), 0x4);
        assert_eq!(sfgao_to_file_attributes(SFGAO_FOLDER.0), 0x10);
        assert_eq!(sfgao_to_file_attributes(SFGAO_COMPRESSED.0), 0x800);
        assert_eq!(sfgao_to_file_attributes(SFGAO_ENCRYPTED.0), 0x4000);
        // 併存しても取りこぼさない。
        assert_eq!(
            sfgao_to_file_attributes(SFGAO_FOLDER.0 | SFGAO_HIDDEN.0 | SFGAO_SYSTEM.0),
            0x10 | 0x2 | 0x4
        );
    }

    #[test]
    fn query_mask_covers_exactly_the_bits_the_conversion_consumes() {
        // `GetAttributes` はマスクに含めたビットしか返さない。マスクから漏れたビットは
        // 変換側が対応していても永遠に立たないので、両者が一致することを等式で縛る。
        let mapped_bits: u32 = (0..32)
            .map(|b| 1_u32 << b)
            .filter(|&bit| sfgao_to_file_attributes(bit) != 0)
            .fold(0, |acc, bit| acc | bit);
        assert_eq!(
            mapped_bits, SFGAO_QUERY_MASK,
            "SFGAO_QUERY_MASK(0x{SFGAO_QUERY_MASK:08X}) と変換対象(0x{mapped_bits:08X}) が食い違う"
        );
    }

    // ─── ごみ箱を基点にした検索の能力宣言（#1586）──────────────────────────
    //
    // `supports_search` は純粋な判定（COM を触らない）ので、実装そのものをここで突く。
    // バックエンド側（`search_filesystem.rs`）はこの答えにどう従うかだけをテストする。

    use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
    use crate::infrastructure::com_scope::ComScope;

    fn bin_path() -> PathBuf {
        PathBuf::from(RECYCLE_BIN_PARSING_NAME)
    }

    /// **ごみ箱配下の解析名（`::{645FF040-…}\<名前>`）は、シェル自身が解決しない**
    /// （#1604 の実測, 2026-08-13。`SHCreateItemFromParsingName` が `E_FAIL`）。
    ///
    /// [`RECYCLE_BIN_PARSING_NAME`] の doc と
    /// [`VirtualPath::is_recycle_bin`](crate::domain::virtual_path::VirtualPath::is_recycle_bin)
    /// が「配下を見なくてよい」根拠にしている前提そのもの。**この等式が落ちたとき**（＝配下形が
    /// 解決するようになったとき）が、ルート一致で足りるかを見直す合図になる。#1572 の教訓
    /// （実在しない解析名を根拠に置くと、モック越しでは緑のまま誤った主張が残る）で、ここだけは
    /// 実 API を叩いて確かめる。名前の実在には依存しない——ごみ箱に実在する `$R…` 名を渡しても
    /// 同じく失敗する。
    #[test]
    fn the_shell_does_not_resolve_a_path_below_the_bin() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        assert!(fs.exists(&bin_path()), "ごみ箱そのものは解決する");
        assert!(
            !fs.exists(&bin_path().join("DeletedFolder")),
            "ごみ箱配下の解析名は解決しない（この形は生成側にも無い）"
        );
    }

    #[test]
    fn only_the_recycle_bin_is_searchable_through_the_shell() {
        let fs = ShellFileSystem::new();
        let q = SearchQuery::new("report");
        assert!(fs.supports_search(&bin_path(), &q));
        // GUID の大小文字で判定が変わらない（config から小文字で戻る経路がある）。
        assert!(fs.supports_search(&PathBuf::from(RECYCLE_BIN_PARSING_NAME.to_lowercase()), &q));

        // **ごみ箱の中のフォルダーは引き受けない**（PR#1603 レビュー P2）。そこを基点にすると
        // 列挙されるのは削除フォルダーの中身で、`undelete` を持たない＝戻せない。この形は
        // 現状シェルが解決しないので到達しないが（#1604）、解決するようになったときに
        // 素通しにならないよう形の側でも閉じておく。
        assert!(!fs.supports_search(
            &PathBuf::from(format!(r"{RECYCLE_BIN_PARSING_NAME}\DeletedFolder")),
            &q
        ));
        // 末尾の区切りだけの違いはルートとして扱う。
        assert!(fs.supports_search(&PathBuf::from(format!(r"{RECYCLE_BIN_PARSING_NAME}\")), &q));

        // 他のシェル名前空間（PC / ネットワーク）は引き受けない。引き受けると、全ドライブを
        // シェル越しに走査する検索が黙って走る。
        assert!(!fs.supports_search(
            &PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            &q
        ));
        assert!(!fs.supports_search(
            &PathBuf::from("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}"),
            &q
        ));
        // `$Recycle.Bin` の実体を開いていてもシェル名前空間ではない。
        assert!(!fs.supports_search(&PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21"), &q));
    }

    /// 平坦な列挙では答えが出せない条件は引き受けない。**とくに `after:`**——シェルの列挙は
    /// 更新日時を返さないため（`last_modified` が常に `None`, #1564 の残件）、引き受けると
    /// `SearchMatcher` が全件を落として**エラーもなく 0 件**になる。
    #[test]
    fn conditions_that_need_more_than_a_flat_listing_are_declined() {
        let fs = ShellFileSystem::new();
        for text in [
            "report content:needle",
            "report after:2026-01-01",
            "report empty:folders",
        ] {
            assert!(
                !fs.supports_search(&bin_path(), &SearchQuery::parse_omnibar_text(text)),
                "`{text}` は平坦な列挙では答えを出せない"
            );
        }
        // 名前と種類は項目名だけで判定できるので通す。
        assert!(fs.supports_search(
            &bin_path(),
            &SearchQuery::parse_omnibar_text("report type:image")
        ));
    }

    /// シェルの列挙が更新日時を返さないという前提そのものを固定する。ここが将来
    /// `PKEY_DateDeleted` 等で埋まったら `after:` を引き受けられるようになるので、
    /// **この等式が落ちたときが `supports_search` を見直す合図**になる。
    #[test]
    fn shell_listings_carry_no_timestamp() {
        let item = FileItem::new(
            "report.txt".into(),
            PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R0AK2OO.txt"),
            FileType::File,
            0,
            None,
            0,
        );
        let query = SearchQuery::parse_omnibar_text("report after:2020-01-01");
        assert!(
            !query.matcher().matches(&item),
            "更新日時の無い項目は `after:` を満たすと確認できないため除外される"
        );
    }
}
