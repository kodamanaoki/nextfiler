//! プレゼンテーション層のユーティリティ

use crate::application::job_manager::WindowHandle;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

/// Win32 の `HWND` を application 境界の [`WindowHandle`] へ変換する。JobManager の
/// `request_*` にウィンドウを渡す際、presentation 側でこの変換を通して windows crate 型を
/// application へ露出させない（#694）。
impl From<HWND> for WindowHandle {
    fn from(hwnd: HWND) -> Self {
        WindowHandle(hwnd.0 as isize)
    }
}

/// ホームノードに流用する UsersFiles シェルフォルダーの parsing name（#656）。
pub const HOME_PARSING_NAME: &str = "::{59031a47-3f72-44a7-89c5-5595fe6b30ee}";

/// ツリーのホーム/セクションノード（#656）の固定ローカライズ表示名。
///
/// ツリー・タブ・アドレスバーで同じ名前を出すための単一ソース。ホームはシェルの
/// 表示名（ユーザー名）ではなく固定で「ホーム」を使う。該当しないパスは `None`。
pub fn section_display_name(vpath: &VirtualPath) -> Option<String> {
    match vpath {
        VirtualPath::Shell(s) if s == HOME_PARSING_NAME => Some(crate::fl!("tree-home")),
        // セクション見出し（`pinned://` / `drives://` / `cloud://`）の表示名は
        // section_spec レジストリを単一ソースとして引く（配線集約 #664）。
        VirtualPath::Physical(p) => {
            crate::application::navigator::section_spec_for(&p.to_string_lossy())
                .map(|spec| (spec.display_name)())
        }
        _ => None,
    }
}

/// 履歴ドロップダウン等でロケーションを表示する名前（#656）。
/// ホーム/セクションノードは固定ローカライズ名、それ以外は `address_bar_path()`。
pub fn display_path(vpath: &VirtualPath) -> String {
    section_display_name(vpath).unwrap_or_else(|| vpath.address_bar_path())
}

/// 実体（バイトストリーム）を持たない合成コンテナ項目のパスか（#656）。
///
/// クラウドセクションのサービスルート（SharePoint 等）、SharePoint サイトノード、
/// OneDrive ログインプレースホルダーはいずれも `open_read` できず、ドラッグ元にできない
/// （遅延レンダリング `IDataObject` に載せると空/エラードロップになる）。ドラッグ開始の
/// 抑止判定に使う。実フォルダー（`gdrive://{id}` の実 ID・実 SharePoint URL 等）は含めない。
pub fn is_synthetic_container_path(path: &str) -> bool {
    crate::application::navigator::service_svg_id(path).is_some()
        || path
            .starts_with(crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX)
        || path == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_PERSONAL_PATH
        || path == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_BUSINESS_PATH
}

/// 「ピン留め」セクション見出し（`pinned://`, #657）か。
pub fn is_pinned_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH
    )
}

/// 「ドライブ」セクション見出し（`drives://`, #656）か。
pub fn is_drives_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH
    )
}

/// 「クラウドドライブ」セクション見出し（`cloud://`, #656）か。
pub fn is_cloud_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH
    )
}

/// 現在フォルダーがサブツリー一括適用（#485・`ApplyViewPropsJob`）の対象にできる
/// 「実ディレクトリツリー」か。走査は開始時の `FileSystem` を子孫にも使い続けるため、
/// ルート（や site）以外を `PathNotFound` にする疑似 FS を起点にすると走査が直下で破綻し、
/// 子孫を全置換だけしてサブツリーには適用しない不整合が起きる。以下は対象外とする:
/// - 検索結果（`search://`）: 一時ビュー。
/// - セクション見出し（`pinned://` / `drives://` / `cloud://` / `wsl://`）: `SectionRootFileSystem`
///   はルート以外を `PathNotFound` にする。判定はスキームレジストリ（`is_section_root`）へ委ねる
///   ので、セクションが増えてもここは変更不要（#658）。
/// - 合成ルート（`onedrive-root://` / `sharepoint-root://` / `sharepoint-site://{url}` /
///   各クラウドサービスルート・OneDrive ログインプレースホルダー）: 子で実 FS へ切り替わるため、
///   開始時の疑似 FS ではルート/site 以外（実ドライブ/ライブラリ URL）を列挙できない。
/// - ごみ箱（Shell の RecycleBin）: 再帰適用の意味を持たない。
pub fn supports_apply_view_props(vpath: &VirtualPath) -> bool {
    if vpath.search_base().is_some() {
        return false;
    }
    // セクション見出しと、合成ルート（子で実 FS へ切り替わる疑似 FS）。いずれも
    // `VirtualPath::Physical` の疑似パス文字列で表現される。
    if let VirtualPath::Physical(p) = vpath {
        let s = p.to_string_lossy();
        if crate::application::navigator::is_section_root(&s)
            || s == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH
            || s == crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH
            || is_synthetic_container_path(&s)
        {
            return false;
        }
    }
    if let VirtualPath::Shell(s) = vpath
        && s.to_ascii_uppercase()
            .contains("645FF040-5081-101B-9F08-00AA002F954E")
    {
        return false;
    }
    true
}

/// ハイライト選択（`is_selected`）の要約（#680）。`..` を除く選択件数、ファイルのみのサイズ
/// 合計、ファイルを 1 つ以上含むか。フォルダーはサイズに含めない（Explorer 準拠・再帰計算
/// しない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SelectionSummary {
    pub count: usize,
    pub size: u64,
    pub has_file: bool,
}

/// 選択項目の参照列から要約を集計する（#680）。`..`（ParentDir）は件数にもサイズにも含めない。
///
/// ステータスバーは選択が変わるたびにこれを呼ぶため、`FileItem` を複製せず参照のまま畳み込む。
/// 呼び出し側（ビュー）はモデル上の参照をそのまま渡せる。
pub fn summarize_selection<'a>(items: impl Iterator<Item = &'a FileItem>) -> SelectionSummary {
    let mut s = SelectionSummary::default();
    for item in items {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        s.count += 1;
        if !item.is_dir() {
            s.size = s.size.saturating_add(item.size);
            s.has_file = true;
        }
    }
    s
}

/// バイト数を人間可読な文字列へ整形する（ステータスバーの選択サイズ・ディスク容量、
/// プレビューのメタ行で共有 #680）。1024 進で B/KB/MB/GB/TB、B のみ整数、他は小数第1位。
pub fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// `GetDiskFreeSpaceExW` で空き/総容量を問い合わせられるローカルディスクパスなら、その物理
/// パスを返す（ステータスバーのドライブ空き容量表示 #680）。
///
/// 対象はドライブレター配下（`C:\...` の [`std::path::Prefix::Disk`] / `VerbatimDisk`）のみ。
/// UNC（`\\server\share`）・クラウド・アーカイブ内・疑似 FS セクションは `None`（`as_physical_path`
/// が `Physical` のみ `Some` を返すため、Disk 接頭辞判定と併せて非ディスクを弾く）。
pub fn local_disk_query_path(vpath: &VirtualPath) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    let path = vpath.as_physical_path()?;
    match path.components().next() {
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
        {
            Some(path.clone())
        }
        _ => None,
    }
}

/// `GetDiskFreeSpaceExW` で `(空き, 総容量)` バイトを問い合わせる（#680 / #881）。取得失敗は `None`。
/// 空きは呼び出し元に割り当て可能な量（クォータ反映）を使う。
///
/// ステータスバー（#680）とドライブバー（#881）の単一ソース。**同期呼び出しなので UI スレッド
/// から直接呼ばない** — 遅いドライブでは秒単位で返らない（[`spawn_disk_free_total`] を通すこと）。
/// 常時ポーリングもせず、ナビゲーション・ドロップダウンを開く・hover 開始といった**節目でのみ**
/// 起こす。未準備メディアや切断済みマップドライブを含み得る問い合わせは
/// [`with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors)
/// で包む（包まないと「ディスクを挿入してください」ダイアログが出る／長時間ブロックする）。
pub fn disk_free_total(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_to_caller = 0u64;
    let mut total = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_to_caller),
            Some(&mut total),
            None,
        )
        .ok()?;
    }
    Some((free_to_caller, total))
}

/// [`disk_free_total`] を背景スレッドで呼び、結果を `on_done` へ渡す（#881 / #1192）。
/// スレッドを起こせなかったときは `false`（`on_done` は呼ばれない）。
///
/// **UI スレッドからディスク容量を問い合わせる唯一の入口。** `GetDiskFreeSpaceExW` は速いとは
/// 限らず、実機のマップネットワークドライブでは接続中かつコールドのとき 5,841ms を計測している
/// （ウォームは 1ms、ローカル固定ディスクは 0ms）。同期で呼ぶとその間アプリが固まるため、
/// ドライブバーのドロップダウン（#881）もステータスバー（#1192）もここを通す。
///
/// この関数が一手に引き受ける約束は 3 つ:
///
/// - [`with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors)
///   で包む。包まないと未準備メディアで「ディスクを挿入してください」ダイアログが出て、
///   切断済みマップドライブでは何十秒も返らない。エラーモードは**スレッドごと**の設定なので、
///   呼び出し元で包んでも効かない — ワーカーの中で包む必要がある。
/// - `thread::Builder` を使う。`thread::spawn` は生成に失敗すると panic するため、UI スレッド
///   （wnd_proc）から呼ぶ経路ではプロセスごと落ちる。
/// - 打ち切りは呼び出し元に任せる。ここは待たない（待つかどうかは呼び出し元の文脈次第で、
///   ドロップダウンだけが予算付きで待つ）。
pub fn spawn_disk_free_total(
    path: PathBuf,
    on_done: impl FnOnce(Option<(u64, u64)>) + Send + 'static,
) -> bool {
    std::thread::Builder::new()
        .name("nf-disk-probe".to_string())
        .spawn(move || {
            let probed =
                crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
                    disk_free_total(&path)
                });
            on_done(probed);
        })
        .is_ok()
}

/// `(空き, 総容量)` を「空き 120.5 GB / 全体 465.8 GB」へ整形する（#680 / #881）。
///
/// ステータスバーのディスクセグメントとドライブバー（ドロップダウン項目・ツールチップ）で
/// 文言を共有するための単一ソース。
pub fn format_disk_free_total(free: u64, total: u64) -> String {
    crate::fl!(
        "status-disk",
        free = format_size(free),
        total = format_size(total)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::SearchQuery;
    use std::path::PathBuf;

    #[test]
    fn test_supports_apply_view_props_allows_real_directories() {
        // 実ローカルフォルダー・UNC・実クラウドフォルダーは対象。
        assert!(supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(r"C:\Users\foo\Documents")
        )));
        assert!(supports_apply_view_props(&VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("abc".into(), "Folder".into())
            ],
        }));
    }

    /// セクション疑似ルートは SectionRootFileSystem がルートしか列挙できず走査が破綻するため
    /// 対象外（#485 レビュー P1）。判定はレジストリ駆動なので、**登録済みの全セクション**を
    /// 総なめして 1 つも取りこぼしていないことを確かめる（#658 で `wsl://` を追加した際、
    /// 個別列挙のままだと追加漏れに気づけなかった）。
    #[test]
    fn test_supports_apply_view_props_rejects_section_roots() {
        let sections = crate::application::navigator::section_specs();
        assert!(!sections.is_empty(), "セクションが 1 つも登録されていない");
        for spec in sections {
            assert!(
                !supports_apply_view_props(&VirtualPath::from_physical(PathBuf::from(
                    spec.root_path
                ))),
                "section root={}",
                spec.root_path
            );
        }
    }

    /// WSL の**実体**（`\\wsl.localhost\Ubuntu`）は UNC の実ディレクトリなので対象に含める。
    /// セクション見出し `wsl://` を弾く判定が、配下の実パスまで巻き込まないことの確認（#658）。
    #[test]
    fn test_supports_apply_view_props_allows_wsl_distribution_paths() {
        assert!(supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(r"\\wsl.localhost\Ubuntu")
        )));
        assert!(supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\user")
        )));
    }

    #[test]
    fn test_supports_apply_view_props_rejects_synthetic_roots() {
        // 合成ルート（子で実 FS へ切り替わる疑似 FS）も対象外（#485 レビュー P1 再指摘）。
        // OneDriveRootFileSystem / SharePointRootFileSystem は root/site 以外を PathNotFound に
        // するため、起点にすると走査が直下で止まり実ドライブ/ライブラリを全置換してしまう。
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH)
        )));
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH)
        )));
        // sharepoint-site://{site_url} サイトノード（接頭辞一致）。
        let site = format!(
            "{}https://contoso.sharepoint.com/sites/Team",
            crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX
        );
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(site)
        )));
        // OneDrive ログインプレースホルダー。
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_PERSONAL_PATH)
        )));
    }

    // ─── 選択サマリ（#680） ─────────────────────────────────────────────────

    fn file_item(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    fn folder_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn parent_item() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// サイズはファイルのみ合算し、フォルダーは件数には入るがサイズには効かないこと。
    #[test]
    fn test_summarize_selection_sums_files_only() {
        let items = [
            file_item("a.txt", 100),
            folder_item("dir"),
            file_item("b.bin", 924),
        ];
        let sel = summarize_selection(items.iter());
        assert_eq!(sel.count, 3, "folders are counted in the selection total");
        assert_eq!(
            sel.size, 1024,
            "only file sizes are summed; folders add nothing"
        );
        assert!(sel.has_file);
    }

    /// フォルダーだけの選択は `has_file=false`（サイズを出さない側へ倒す）。
    #[test]
    fn test_summarize_selection_folders_only_reports_no_file() {
        let items = [folder_item("a"), folder_item("b")];
        let sel = summarize_selection(items.iter());
        assert_eq!(sel.count, 2);
        assert_eq!(sel.size, 0);
        assert!(!sel.has_file);
    }

    /// `..`（ParentDir）は件数にもサイズにも含めない。
    #[test]
    fn test_summarize_selection_excludes_parent_dir() {
        let items = [parent_item(), file_item("a.txt", 10)];
        let sel = summarize_selection(items.iter());
        assert_eq!(sel.count, 1);
        assert_eq!(sel.size, 10);
    }

    /// 選択なしは空要約（セグメントを出さない側へ倒す）。
    #[test]
    fn test_summarize_selection_empty() {
        let sel = summarize_selection([].iter());
        assert_eq!(sel, SelectionSummary::default());
    }

    #[test]
    fn test_format_size_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn test_local_disk_query_path_accepts_drive_letters() {
        // ドライブレター配下は物理パスをそのまま返す（空き容量問い合わせ対象）。
        assert_eq!(
            local_disk_query_path(&VirtualPath::from_physical(PathBuf::from(r"C:\Users\foo"))),
            Some(PathBuf::from(r"C:\Users\foo"))
        );
        assert_eq!(
            local_disk_query_path(&VirtualPath::from_physical(PathBuf::from(r"D:\"))),
            Some(PathBuf::from(r"D:\"))
        );
    }

    #[test]
    fn test_local_disk_query_path_rejects_unc_and_non_physical() {
        // UNC（\\server\share）は取得対象外（受け入れ条件: 非対応FSでは出ない）。
        assert_eq!(
            local_disk_query_path(&VirtualPath::from_physical(PathBuf::from(
                r"\\server\share\dir"
            ))),
            None
        );
        // クラウド（非 Physical）は対象外。
        assert_eq!(
            local_disk_query_path(&VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            }),
            None
        );
        // 疑似 FS セクション見出しは Physical だがドライブレターを持たないため対象外。
        assert_eq!(
            local_disk_query_path(&VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH
            ))),
            None
        );
    }

    #[test]
    fn test_disk_free_total_reads_a_real_local_drive() {
        // CI（windows-latest）でも開発機でも `C:\` は必ず存在する。値そのものは環境依存なので
        // 「取れること」と自明な不変条件（総容量 > 0・空き <= 総容量）だけを見る。
        let (free, total) =
            disk_free_total(std::path::Path::new("C:\\")).expect("C:\\ の容量は取得できるはず");
        assert!(total > 0, "総容量が 0: free={free} total={total}");
        assert!(
            free <= total,
            "空きが総容量を超えた: free={free} total={total}"
        );
    }

    #[test]
    fn test_format_disk_free_total_interpolates_both_sizes() {
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });

        // 実行環境の言語（en/ja）で語順・語彙が変わるため、文面ではなく**両方の整形済みサイズが
        // 現れること**を見る。
        let text = format_disk_free_total(1024 * 1024 * 1024, 4 * 1024 * 1024 * 1024);
        assert!(text.contains("1.0 GB"), "空きが落ちている: {text}");
        assert!(text.contains("4.0 GB"), "総容量が落ちている: {text}");
    }

    #[test]
    fn test_supports_apply_view_props_rejects_search_and_recycle_bin() {
        // 検索結果（一時ビュー）は対象外。
        let search = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\data"))),
            query: SearchQuery::new("report"),
        };
        assert!(!supports_apply_view_props(&search));
        // ごみ箱（Shell の RecycleBin GUID）は対象外。
        let recycle = VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string());
        assert!(!supports_apply_view_props(&recycle));
    }
}
