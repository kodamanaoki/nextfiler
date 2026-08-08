//! プレゼンテーション層のユーティリティ

use crate::application::job_manager::WindowHandle;
use crate::application::transfer_rate::TransferRate;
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

/// ホームノードの**アイコン**に流用する UsersFiles シェルフォルダーの parsing name（#656）。
///
/// #681 でホームの行き先は `home://` 疑似ルートへ移ったが、ツリー上の見た目を変えないため
/// アイコンだけは引き続きこのシェルフォルダーから引く
/// （[`section_header_icon`](crate::presentation::icon_helper::section_header_icon)）。
pub const HOME_PARSING_NAME: &str = "::{59031a47-3f72-44a7-89c5-5595fe6b30ee}";

/// ツリーのホーム/セクションノード（#656）の固定ローカライズ表示名。
///
/// ツリー・タブ・アドレスバーで同じ名前を出すための単一ソース。ホーム（`home://`）を含む
/// セクション見出しはすべて scheme レジストリから引く（配線集約 #664 / #681）。
/// 該当しないパスは `None`。
pub fn section_display_name(vpath: &VirtualPath) -> Option<String> {
    match vpath {
        // セクション見出し（`home://` / `pinned://` / `drives://` / `cloud://` / `wsl://`）の
        // 表示名は scheme レジストリを単一ソースとして引く。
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

/// 進捗ダイアログに出す「速度・残り時間」の 1 行を組み立てる（#904）。
///
/// 残りバイト数が分からないジョブ（複数項目のクロス FS 転送など）は速度だけになる。
pub fn format_transfer_rate(rate: &TransferRate) -> String {
    let speed = crate::fl!("progress-speed", size = format_size(speed_bytes(rate)));
    match rate.eta {
        Some(eta) => {
            let eta = crate::fl!("progress-eta", time = format_duration(eta));
            crate::fl!("progress-rate-line", speed = speed, eta = eta)
        }
        None => speed,
    }
}

/// 速度をバイト毎秒の整数へ落とす。NaN / 負値 / 無限大は 0 として扱う
/// （`as u64` は NaN を 0、範囲外を飽和させるが、意図を明示しておく）。
pub fn speed_bytes(rate: &TransferRate) -> u64 {
    if rate.bytes_per_sec.is_finite() && rate.bytes_per_sec > 0.0 {
        rate.bytes_per_sec as u64
    } else {
        0
    }
}

/// 表示用に丸めたあとの残り時間の内訳（#904）。どのカタログキーを引くかもこれで決まる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationParts {
    Seconds(u64),
    Minutes(u64),
    MinutesSeconds(u64, u64),
    HoursMinutes(u64, u64),
}

/// 残り時間を表示用の粒度へ丸める（#904）。
///
/// **秒は 5 秒刻みに切り上げる**。移動平均の推定にそれ以上の精度は無く、1 秒ずつ
/// 減る表示は目で追いづらい。0 秒は出さない（下限 5 秒）。
///
/// **丸めてから単位を決める**のが要点。先に単位を決めると、丸めが次の単位ちょうどへ
/// 届いたときに「約 60 秒」「3 分 60 秒」「約 60 分」が出てしまう。
pub fn duration_parts(remaining: std::time::Duration) -> DurationParts {
    let total = (remaining.as_secs_f64().ceil() as u64).div_ceil(5).max(1) * 5;
    if total < 60 {
        return DurationParts::Seconds(total);
    }
    if total < 3600 {
        let minutes = total / 60;
        return match total % 60 {
            0 => DurationParts::Minutes(minutes),
            secs => DurationParts::MinutesSeconds(minutes, secs),
        };
    }
    DurationParts::HoursMinutes(total / 3600, (total % 3600) / 60)
}

/// 残り時間を表示用に整形する（#904）。丸め規則は [`duration_parts`] が持つ。
pub fn format_duration(remaining: std::time::Duration) -> String {
    match duration_parts(remaining) {
        DurationParts::Seconds(s) => crate::fl!("duration-seconds", seconds = s),
        DurationParts::Minutes(m) => crate::fl!("duration-minutes", minutes = m),
        DurationParts::MinutesSeconds(m, s) => {
            crate::fl!("duration-minutes-seconds", minutes = m, seconds = s)
        }
        DurationParts::HoursMinutes(h, m) => {
            crate::fl!("duration-hours-minutes", hours = h, minutes = m)
        }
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

/// パスが在るかの 3 値（#1198）。「無い」と「分からない」を分けるための型。
///
/// 存在確認の用途は**外部削除の検知**（#552）で、`Missing` はそのまま「表示中フォルダーを畳んで
/// 祖先へ飛ぶ」という後戻りできない動作に繋がる。ネットワークが一瞬途切れただけで飛ばされては
/// たまらないので、`Missing` は**確かに無いと分かったときだけ**にする。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathPresence {
    /// 在る（アクセス拒否など「開けないが在る」も含む）。
    Present,
    /// 確かに無い。振り分けは [`presence_from_error`] を参照。
    Missing,
    /// 判定できない（ネットワーク断・共有消失・タイムアウト等）。**在る側として扱う。**
    Unknown,
}

impl PathPresence {
    /// 「確かに無い」か。フォールバックを起こしてよいのはこれが真のときだけ。
    pub fn is_missing(self) -> bool {
        self == PathPresence::Missing
    }
}

/// `GetFileAttributesW` の失敗コードを [`PathPresence`] へ振り分ける（#1198）。
///
/// Win32 API を呼ばない純粋関数にして、分類の誤りを単体テストで捕まえられるようにしている。
/// ここが甘いと「ネットワークが一瞬切れただけで表示中フォルダーから飛ばされる」か、逆に
/// 「本当に消えたのに残骸を表示し続ける」のどちらかになる。
fn presence_from_error(code: u32) -> PathPresence {
    use windows::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE, ERROR_INVALID_NAME, ERROR_PATH_NOT_FOUND,
    };
    // 「その名前のものは無い」と言い切れるコードだけを Missing にする。ERROR_INVALID_DRIVE は
    // ドライブ自体の割り当てが無い（マップ解除済み）＝表示し続けても意味が無いので Missing 側。
    //
    // 残りはすべて Unknown ＝**在る側**。ネットワーク断（ERROR_BAD_NETPATH /
    // ERROR_NETNAME_DELETED / ERROR_SEM_TIMEOUT 等）は相手が落ちているだけで共有は消えて
    // いない場合があり、飛ばしてしまうと復帰時に戻れない。アクセス拒否・共有違反は
    // 「開けないが在る」。未知のコードも同じ扱いにして安全側へ倒す。
    if code == ERROR_FILE_NOT_FOUND.0
        || code == ERROR_PATH_NOT_FOUND.0
        || code == ERROR_INVALID_NAME.0
        || code == ERROR_INVALID_DRIVE.0
    {
        PathPresence::Missing
    } else {
        PathPresence::Unknown
    }
}

/// ファイルシステム呼び出しの失敗を [`PathPresence`] へ振り分ける（#1310）。
///
/// [`presence_from_error`] のクラウド／接続型 FS 版。あちらが Win32 の失敗コードを見るのに対し、
/// こちらは [`AppError`] のバリアントを見る。判定の重み（`Missing` は後戻りできない動作に繋がる）
/// も安全側の倒し方も同じで、**確かに無いと分かったときだけ** `Missing` にする。
///
/// `Missing` は [`AppError::PathNotFound`] だけ。クラウドの「無い」は各 FS が HTTP 404 や
/// SFTP の `NoSuchFile` からこのバリアントへ落としており、ここはその表明をそのまま受ける
/// （振り分けを FS ごとに散らさない）。
///
/// 残りはすべて `Unknown` ＝**在る側**。とくに [`AppError::Unauthorized`] /
/// [`AppError::AuthenticationError`] は「見えないだけで在る」典型で、認証が切れた瞬間に表示中
/// フォルダーから飛ばされては困る。通信断（`Io` / 各サービスのエラー文字列）も同じ。
pub fn presence_from_app_error(err: &crate::domain::error::AppError) -> PathPresence {
    use crate::domain::error::AppError;
    match err {
        AppError::PathNotFound(_) => PathPresence::Missing,
        _ => PathPresence::Unknown,
    }
}

/// `fs` にとって `path` が在るか（#1310）。[`path_presence`] のファイルシステム版。
///
/// **ネットワーク往復を伴うので UI スレッドから呼ばないこと。** クラウド FS の `get_item` は
/// `block_on_async` で同期 HTTP になる（#1198 / #1206 で潰した禁じ手そのもの）。
pub fn fs_path_presence(
    fs: &dyn crate::domain::file_system::FileSystem,
    path: &crate::domain::virtual_path::VirtualPath,
) -> PathPresence {
    match fs.get_item(&path.fs_boundary_path()) {
        Ok(_) => PathPresence::Present,
        Err(e) => presence_from_app_error(&e),
    }
}

/// verbatim 化すると**意味が変わる**パスか（#1198・PR#1204 レビュー指摘）。
///
/// `\\?\` を付けると OS はパスを一切正規化しなくなる。通常名前空間が黙って行っている解決に
/// 依存したパスをそのまま verbatim 化すると、**別のものを照会して健在なフォルダーを `Missing` に
/// 化けさせる**。実機で確かめた差は次のとおり（`foo\bar` だけが実在する状態での `GetFileAttributesW`）:
///
/// | パス | 通常 | verbatim | `Path::exists()`（置き換え前） |
/// | --- | --- | --- | --- |
/// | `foo.\bar`（中間の末尾ピリオド） | OK | err=3 | true |
/// | `foo \bar`（中間の末尾スペース） | err=3 | err=3 | false |
/// | `foo\bar.`（末尾ピリオド） | OK | err=2 | true |
/// | `foo\bar `（末尾スペース） | OK | err=2 | true |
/// | `foo\.\bar` | OK | err=3 | true |
///
/// 置き換え前の `Path::exists()` は通常名前空間の結果と一致する。それを維持するため、
/// **セグメントが `.` / `..` そのもの**か、**末尾がピリオドまたはスペース**なら変換しない。
/// 変換しなくても短いパスは通常どおり照会できる（失うのは `MAX_PATH` 超での長パス対応だけで、
/// この種の名前と長パスが同時に来ることは実質無い）。
///
/// 判定に [`std::path::Path::components`] は**使えない**。途中の `.` は正規化されて列挙されない
/// ため（`C:\foo\.\bar` は `foo`, `bar` の 2 つになる）ガードを素通りする。生の UTF-16 コード単位を
/// 見るので、サロゲートを壊すこともない（区切りも `.` もスペースも ASCII なので、サロゲートの
/// 下位単位と取り違える余地が無い）。
fn relies_on_win32_normalization(units: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    const SPACE: u16 = b' ' as u16;
    units
        .split(|&u| u == b'\\' as u16 || u == b'/' as u16)
        .any(|seg| {
            seg == [DOT] || seg == [DOT, DOT] || matches!(seg.last(), Some(&DOT) | Some(&SPACE))
        })
}

/// パスを Win32 へ渡す UTF-16（NUL 終端）へ変換する。可能なら **extended-length 形式**
/// （`\\?\C:\…` / `\\?\UNC\server\share\…`）にする（#1198・PR#1204 レビュー指摘）。
///
/// # なぜ要るか（実測）
///
/// このリポジトリの manifest に `longPathAware` は無いため、通常形式のまま渡すと **`MAX_PATH`
/// (260) を超えたパスで `GetFileAttributesW` が `ERROR_PATH_NOT_FOUND` を返す**。327 文字の
/// 実在するディレクトリで実測したところ、通常形式は `INVALID(err=3)`、`\\?\` 付きは
/// `OK(attrs=0x10)` だった。err=3 は [`presence_from_error`] が `Missing` に振り分けるコード
/// なので、**健在な深いフォルダーを「消えた」と誤判定して祖先へ飛ばしてしまう**。
///
/// 置き換え前の `Path::exists()` は std が内部で同じ変換を行うため長いパスでも正しく `true` を
/// 返していた。この関数はその挙動を維持するためにある。
///
/// # 変換しない場合
///
/// verbatim パスは OS 側で正規化されない（`.` / `..` が解決されず、`/` も区切りとして扱われない）。
/// 変換すると意味が変わってしまうものはそのまま渡す:
///
/// - 相対パス（アーカイブ内部パス等）— 起点が無いので verbatim 化できない
/// - 既に `\\?\` / `\\.\` で始まるもの — 二重に付けない
/// - 通常名前空間の正規化に依存するもの（[`relies_on_win32_normalization`]）
///
/// # 組み立ては UTF-16 コード単位のまま行う（レビュー指摘 P2）
///
/// 途中で `to_string_lossy()` を挟むと、Windows で有効な**未対のサロゲート**を含むフォルダー名が
/// U+FFFD へ置換され、**存在しない別のパス**を `GetFileAttributesW` へ渡すことになる（健在な
/// フォルダーが `Missing` に化ける）。同じ境界は `terminal_launch.rs` の
/// `lone_surrogates_in_folder_names_survive` でも守っている。接頭辞の付加も `/`→`\` の置換も
/// ASCII のコード単位だけを触るので、サロゲートに触れずに済む。
fn verbatim_wide(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};

    const BACKSLASH: u16 = b'\\' as u16;
    const SLASH: u16 = b'/' as u16;
    /// `\\?\`
    const VERBATIM: [u16; 4] = [BACKSLASH, BACKSLASH, b'?' as u16, BACKSLASH];
    /// `UNC\`
    const UNC: [u16; 4] = [b'U' as u16, b'N' as u16, b'C' as u16, BACKSLASH];

    fn terminated(mut units: Vec<u16>) -> Vec<u16> {
        units.push(0);
        units
    }

    let units: Vec<u16> = path.as_os_str().encode_wide().collect();

    if !path.is_absolute() {
        return terminated(units);
    }
    // 通常名前空間の正規化に依存するパスは verbatim 化すると別のものを指す。
    if relies_on_win32_normalization(&units) {
        return terminated(units);
    }

    // verbatim パスは `/` を区切りとして扱わないので `\` へ揃える。変換する場合にだけ行う
    // （既に verbatim なパスの `/` は名前の一部かもしれず、触ると別物になる）。
    let normalized = || -> Vec<u16> {
        units
            .iter()
            .map(|&u| if u == SLASH { BACKSLASH } else { u })
            .collect()
    };

    match path.components().next() {
        // `C:\foo` → `\\?\C:\foo`
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => {
            let mut out = VERBATIM.to_vec();
            out.extend_from_slice(&normalized());
            terminated(out)
        }
        // `\\server\share\foo` → `\\?\UNC\server\share\foo`（先頭の `\\` を落として `UNC\` を挟む）
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(_, _)) => {
            let body = normalized();
            let mut out = VERBATIM.to_vec();
            out.extend_from_slice(&UNC);
            // `Prefix::UNC` は先頭が区切り 2 つであることを保証する。
            out.extend_from_slice(&body[2..]);
            terminated(out)
        }
        // 既に verbatim（`VerbatimDisk` / `VerbatimUNC` / `Verbatim`）・デバイス名などはそのまま。
        _ => terminated(units),
    }
}

/// パスが在るかを **`GetFileAttributesW`** で確かめる（#1198）。
///
/// # `Path::exists()` を使わないこと（実測）
///
/// `Path::exists()` は `std::fs::metadata` ＝ **`CreateFileW` でハンドルを開く**ため、SMB では
/// 実 I/O になる。実機のマップネットワークドライブ（`\\NAS\Share` を `L:` へ割り当て）に対し
/// 1 秒間隔で 25 回叩いた計測では、通常 2〜3ms のところ **13.5s / 20.4s / 27.3s / 47.6s** と
/// 周期的にブロックした。同じ判定を `GetFileAttributesW`（ハンドルを開かない属性問い合わせ）で
/// 行うと**全サンプルが 1ms 未満**だった。表示中フォルダーの存在確認 (#552) は 1 秒周期の
/// `WM_TIMER` から UI スレッドで走るため、前者だとアプリがそのまま数十秒固まる（#1198）。
///
/// 未準備メディアや切断済みマップドライブを含み得るので
/// [`with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors)
/// で包む（包まないと「ディスクを挿入してください」ダイアログが出る／長時間ブロックする）。
/// エラーモードは**スレッドごと**の設定なので、呼ぶスレッドの中で包む必要がある。
pub fn path_presence(path: &std::path::Path) -> PathPresence {
    use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    use windows::core::PCWSTR;

    let wide = verbatim_wide(path);
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        if attrs != INVALID_FILE_ATTRIBUTES {
            return PathPresence::Present;
        }
        presence_from_error(unsafe { windows::Win32::Foundation::GetLastError() }.0)
    })
}

/// [`path_presence`] が `Present` を返すか。`Unknown`（判定不能）も在る側として扱う。
///
/// 「消えていたら畳む」以外の用途——起動時の復元パスの足切りなど——はこちらを使う。
pub fn path_probably_exists(path: &std::path::Path) -> bool {
    !path_presence(path).is_missing()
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
    fn duration_parts_rounds_seconds_up_to_five() {
        use std::time::Duration;
        // 1 秒ずつ減る表示を避けるため 5 秒刻みへ切り上げる。0 秒は出さない。
        assert_eq!(
            duration_parts(Duration::from_millis(1)),
            DurationParts::Seconds(5)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(5)),
            DurationParts::Seconds(5)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(6)),
            DurationParts::Seconds(10)
        );
        // 59 秒は 60 へ切り上がるが「約 60 秒」ではなく分表記へ寄せる。
        assert_eq!(
            duration_parts(Duration::from_secs(59)),
            DurationParts::Minutes(1)
        );
    }

    #[test]
    fn duration_parts_carries_rounded_seconds_into_minutes() {
        use std::time::Duration;
        // 「3 分 60 秒」を出さない。58 秒は 60 へ切り上がるので 1 分繰り上げる。
        assert_eq!(
            duration_parts(Duration::from_secs(3 * 60 + 58)),
            DurationParts::Minutes(4)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(3 * 60)),
            DurationParts::Minutes(3)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(3 * 60 + 11)),
            DurationParts::MinutesSeconds(3, 15)
        );
    }

    #[test]
    fn duration_parts_switches_to_hours_at_one_hour() {
        use std::time::Duration;
        // 3599 秒は 3600 へ切り上がるので「約 60 分」ではなく時間表記になる。
        assert_eq!(
            duration_parts(Duration::from_secs(3599)),
            DurationParts::HoursMinutes(1, 0)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(3600)),
            DurationParts::HoursMinutes(1, 0)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(2 * 3600 + 25 * 60 + 40)),
            DurationParts::HoursMinutes(2, 25)
        );
    }

    #[test]
    fn speed_bytes_rejects_non_finite_and_negative() {
        // 速度 0 のときの ETA は推定器側で落とすが、表示側でも NaN/∞ を通さない。
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0] {
            let rate = TransferRate {
                bytes_per_sec: bad,
                eta: None,
            };
            assert_eq!(speed_bytes(&rate), 0, "{bad}");
        }
        let rate = TransferRate {
            bytes_per_sec: 1536.7,
            eta: None,
        };
        assert_eq!(speed_bytes(&rate), 1536);
    }

    #[test]
    fn presence_from_error_reports_missing_only_when_certain() {
        use windows::Win32::Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE, ERROR_INVALID_NAME, ERROR_PATH_NOT_FOUND,
        };
        // 「その名前のものは無い」と言い切れるコードだけが Missing＝祖先へ畳んでよい。
        for code in [
            ERROR_FILE_NOT_FOUND.0,
            ERROR_PATH_NOT_FOUND.0,
            ERROR_INVALID_NAME.0,
            ERROR_INVALID_DRIVE.0,
        ] {
            assert_eq!(presence_from_error(code), PathPresence::Missing, "{code}");
        }
    }

    #[test]
    fn presence_from_error_keeps_transient_network_failures_unknown() {
        use windows::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_BAD_NETPATH, ERROR_NETNAME_DELETED, ERROR_SEM_TIMEOUT,
        };
        // ネットワークが一瞬途切れた・相手が落ちている・権限が無いだけで表示中フォルダーから
        // 飛ばされてはいけない。実機のマップネットワークドライブでは `Path::exists()` が
        // 39.7 秒待った末に「無い」と答える瞬間が実在した（#1198）。
        for code in [
            ERROR_BAD_NETPATH.0,
            ERROR_NETNAME_DELETED.0,
            ERROR_SEM_TIMEOUT.0,
            ERROR_ACCESS_DENIED.0,
        ] {
            assert_eq!(presence_from_error(code), PathPresence::Unknown, "{code}");
            assert!(!presence_from_error(code).is_missing());
        }
    }

    /// クラウド／接続型 FS 側の振り分け（#1310）。`Missing` は
    /// [`AppError::PathNotFound`] だけ＝各 FS が「確かに無い」と表明したときだけ。
    #[test]
    fn presence_from_app_error_reports_missing_only_for_path_not_found() {
        use crate::domain::error::AppError;
        assert_eq!(
            presence_from_app_error(&AppError::PathNotFound("gdrive://id3".into())),
            PathPresence::Missing
        );
    }

    /// 認証切れ・通信断・サービス側のエラーは **在る側**。ここを `Missing` に倒すと、トークンが
    /// 切れた瞬間や電波が途切れた瞬間に、表示中フォルダーから勝手に飛ばされる。
    #[test]
    fn presence_from_app_error_keeps_auth_and_network_failures_unknown() {
        use crate::domain::error::AppError;
        let errors = [
            AppError::Unauthorized,
            AppError::AuthenticationError("expired".into()),
            AppError::AuthorizationScopeInsufficient("Google Drive".into()),
            AppError::GoogleDriveError("get_drive_file: HTTP 500".into()),
            AppError::DropboxError("timed out".into()),
            AppError::Io(std::io::Error::other("connection reset")),
            AppError::PermissionDenied("gdrive://id3".into()),
        ];
        for e in &errors {
            assert_eq!(presence_from_app_error(e), PathPresence::Unknown, "{e:?}");
            assert!(!presence_from_app_error(e).is_missing(), "{e:?}");
        }
    }

    #[test]
    fn verbatim_wide_converts_only_what_it_may() {
        fn text(p: &str) -> String {
            let w = verbatim_wide(std::path::Path::new(p));
            String::from_utf16_lossy(&w[..w.len() - 1])
        }
        // ドライブ / UNC は extended-length 形式へ。
        assert_eq!(text(r"C:\foo\bar"), r"\\?\C:\foo\bar");
        assert_eq!(text(r"\\server\share\foo"), r"\\?\UNC\server\share\foo");
        // 区切りは `\` へ揃える（verbatim パスは `/` を区切りとして扱わない）。
        assert_eq!(text("C:/foo/bar"), r"\\?\C:\foo\bar");
        // 二重付与しない。
        assert_eq!(text(r"\\?\C:\foo"), r"\\?\C:\foo");
        // `.` / `..` は verbatim では解決されないので触らない。**途中の `.` も**（`components()` は
        // これを正規化して落とすため、そちらで判定すると素通りしてしまう）。
        assert_eq!(text(r"C:\foo\..\bar"), r"C:\foo\..\bar");
        assert_eq!(text(r"C:\foo\.\bar"), r"C:\foo\.\bar");
        assert_eq!(text(r"C:/foo/./bar"), r"C:/foo/./bar");
        assert_eq!(text(r"\\server\share\.\foo"), r"\\server\share\.\foo");
        assert_eq!(text(r"C:\foo\bar\.."), r"C:\foo\bar\..");
        // **セグメント末尾のピリオド / スペースも通常名前空間で落とされる**ので変換しない。
        // verbatim 化すると `foo.` を文字どおり探して、実在する `foo` を取り逃がす。
        assert_eq!(text(r"C:\foo.\bar"), r"C:\foo.\bar");
        assert_eq!(text(r"C:\foo\bar."), r"C:\foo\bar.");
        assert_eq!(text("C:\\foo\\bar "), "C:\\foo\\bar ");
        assert_eq!(text("C:\\foo \\bar"), "C:\\foo \\bar");
        // 名前の**途中**のピリオド／スペースは正規化されないので変換してよい。
        assert_eq!(text(r"C:\a.b\..c\d..e"), r"\\?\C:\a.b\..c\d..e");
        assert_eq!(text("C:\\a b\\c d"), "\\\\?\\C:\\a b\\c d");
        // 相対パス（アーカイブ内部パス等）は起点が無いので変換できない。
        assert_eq!(text(r"docs\readme.txt"), r"docs\readme.txt");
    }

    /// 途中に `.` を挟んだ実在パスを「消えた」と誤判定しないこと（PR#1204 レビュー指摘）。
    ///
    /// verbatim パスでは `.` が解決されないため、`C:\foo\.\bar` を素通しで `\\?\` 化すると
    /// 実在するのに `Missing` になる。`Path::components()` は途中の `.` を正規化して落とすので、
    /// そちらでガードすると素通りする——**同じ絵を実ファイルシステムで固定する**。
    #[test]
    fn path_presence_handles_dot_segments_in_real_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let inner = tmp.path().join("foo").join("bar");
        std::fs::create_dir_all(&inner).expect("create_dir_all");

        let dotted = tmp.path().join("foo").join(".").join("bar");
        assert_eq!(path_presence(&dotted), PathPresence::Present);

        let dotdot = tmp.path().join("foo").join("bar").join("..").join("bar");
        assert_eq!(path_presence(&dotdot), PathPresence::Present);

        // 実在しないものは `.` を挟んでも Missing のまま（ガードで甘くなっていない）。
        let gone = tmp.path().join("foo").join(".").join("no-such-child");
        assert_eq!(path_presence(&gone), PathPresence::Missing);
    }

    /// 末尾ピリオド / スペースを含むパスで、通常名前空間の解決結果を変えないこと（PR#1204 レビュー指摘）。
    ///
    /// 通常名前空間はセグメント末尾のピリオド・スペースを落とすので `foo.\bar` は `foo\bar` を指す。
    /// verbatim 化するとその正規化が無効になり、実在する `foo` を取り逃がして `Missing` になる。
    /// **実在する `foo` を `foo.` 経由で照会する**形で、置き換え前の `Path::exists()` と同じ答えに
    /// なることを実ファイルシステム上で固定する。
    #[test]
    fn path_presence_matches_win32_normalization_for_trailing_dot_and_space() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("foo").join("bar")).expect("create_dir_all");

        // 中間セグメントの末尾ピリオド: 通常名前空間では `foo\bar` に解決される。
        let via_dot = tmp.path().join("foo.").join("bar");
        assert_eq!(path_presence(&via_dot), PathPresence::Present);
        // 末尾セグメントのピリオド / スペースも同様。
        assert_eq!(
            path_presence(&tmp.path().join("foo").join("bar.")),
            PathPresence::Present
        );
        assert_eq!(
            path_presence(&tmp.path().join("foo").join("bar ")),
            PathPresence::Present
        );

        // いずれも置き換え前の判定（`Path::exists()`）と一致していること。
        for p in [
            via_dot,
            tmp.path().join("foo").join("bar."),
            tmp.path().join("foo").join("bar "),
            // 中間セグメントの末尾スペースは通常名前空間でも解決されない（＝どちらも「無い」）。
            tmp.path().join("foo ").join("bar"),
        ] {
            assert_eq!(
                path_presence(&p) != PathPresence::Missing,
                p.exists(),
                "{p:?} は Path::exists() と同じ答えになるべき"
            );
        }
    }

    /// 妥当な UTF-16 でないフォルダー名（未対のサロゲート）を欠落させないこと（PR#1204 レビュー指摘）。
    ///
    /// 組み立ての途中で `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、**存在しない
    /// 別のパス**を `GetFileAttributesW` へ渡す＝健在なフォルダーが `Missing` に化ける。
    /// `terminal_launch.rs::lone_surrogates_in_folder_names_survive` と同じ境界。
    #[test]
    fn verbatim_wide_keeps_lone_surrogates() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>\sub`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x005C, 0x0073, 0x0075, 0x0062,
        ];
        let dir = OsString::from_wide(&raw);
        let got = verbatim_wide(std::path::Path::new(&dir));

        let mut expected: Vec<u16> = r"\\?\".encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.push(0);
        assert_eq!(got, expected);
        assert!(!got.contains(&0xFFFD), "置換文字が混ざってはいけない");
    }

    /// `MAX_PATH`(260) を超える実在フォルダーを「消えた」と誤判定しないこと（PR#1204 レビュー指摘）。
    ///
    /// manifest に `longPathAware` が無いため、通常形式のまま `GetFileAttributesW` へ渡すと
    /// 327 文字の実在ディレクトリで `ERROR_PATH_NOT_FOUND` が返る（実測）。それは `Missing` に
    /// 振り分けられるコードなので、**健在なフォルダーから勝手に祖先へ飛ぶ**回帰になる。
    #[test]
    fn path_presence_handles_paths_longer_than_max_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut deep = tmp.path().to_path_buf();
        let seg = "s".repeat(40);
        // 1 階層ずつなら各段は MAX_PATH 内なので、通常の API でも作れる。
        while deep.to_string_lossy().len() < 320 {
            deep.push(&seg);
            std::fs::create_dir(&deep).expect("create_dir");
        }
        assert!(deep.to_string_lossy().len() > 260, "前提: MAX_PATH 超");

        assert_eq!(path_presence(&deep), PathPresence::Present);
        assert!(path_probably_exists(&deep));

        // 同じ長さでも実在しないものは Missing のまま（変換で判定が甘くなっていない）。
        let gone = deep.join("no-such-child");
        assert_eq!(path_presence(&gone), PathPresence::Missing);
    }

    #[test]
    fn path_presence_reports_real_paths() {
        // 実在するローカルディレクトリは Present、明らかに無い名前は Missing。
        let tmp = std::env::temp_dir();
        assert_eq!(path_presence(&tmp), PathPresence::Present);
        assert!(path_probably_exists(&tmp));

        let missing = tmp.join("nextfiler-1198-does-not-exist");
        assert_eq!(path_presence(&missing), PathPresence::Missing);
        assert!(!path_probably_exists(&missing));
    }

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
