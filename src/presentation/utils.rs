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

/// 「同期フォルダー」セクション見出し（`sync://`, #1508）か。
pub fn is_synced_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH
    )
}

/// 「タグ」セクション見出し（`tag://`, #1318）か。
///
/// **集約ロケーション（`tag://{id}`）は偽。** あちらは `VirtualPath::TagQuery` で、判定は
/// [`VirtualPath::is_tag_query`] が持つ。見出しの子はタグ、集約の子は実体、と扱いが正反対
/// なので、1 つの述語で兼ねてはいけない。
pub fn is_tag_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH
    )
}

/// セクション見出しの一覧（`cloud://` / `tag://`）で、**行アイコンへ直接当てる** SVG
/// リソース（該当なしは `None`, #656 / #1318）。
///
/// これらの行は疑似パスを持つのでロール解決に回すと汎用フォルダーアイコンへ落ちる。そこで
/// 一覧表示側は SVG を直接設定し（`apply_section_listing_icons`）、解決層は同じ行を対象から
/// 外す（`build_role_item`）。**その 2 つが同じ答えを見るための単一ソース**——別々に書くと、
/// 片方だけ足した日に「SVG を当てた直後にロール解決がフォルダーアイコンで上書きする」
/// （あるいはその逆で、当たらないまま解決からも外れて空アイコンになる）。
///
/// タグ（`tag://`）は行ごとの出し分けが無く、すべての行が同じ値札 SVG になる。**色だけが
/// 行ごとに違う**ので、それは [`section_listing_icon`] が別の軸として足す——この関数は
/// テーマや設定に依らない静的な対応表のままにしておく。解決層の除外判定（`build_role_item`）が
/// 引くのはこちらで、除外するかどうかは色を出せるかとは無関係だからである。
pub fn section_listing_svg_id(current: &VirtualPath, item_path: &str) -> Option<u16> {
    if is_cloud_root(current) {
        return crate::application::navigator::service_svg_id(item_path);
    }
    if is_tag_root(current) {
        return Some(crate::presentation::icon_helper::TAG_SECTION_SVG_RES_ID);
    }
    None
}

/// セクション見出しの行／ノードへ当てるアイコン 1 個の指定（#656 / #1318 / #1771）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SectionListingIcon {
    /// 焼く SVG リソース。
    pub res_id: u16,
    /// 焼き付ける色（`0xRRGGBB`）。`None` は SVG の元色のまま。
    pub tint: Option<u32>,
}

/// セクション見出しの行／ノードのアイコンを決める**唯一の点**（#1771）。
///
/// 通るのは 3 つ——ツリーの「タグ」節の初期構築（`build_tree_roots`）、その作り直し
/// （`TreeController::refresh_tag_section`）、`tag://` / `cloud://` の一覧
/// （`apply_section_listing_icons`）。ツリーからは親（`tag://`）を `current` に渡す。
/// **3 つが同じ関数を通ることが要件そのもの**——Issue #1771 は「ツリーと一覧が同じ規則で
/// 色を決めること」を範囲に含んでおり、片方だけで色を導くと、タグを 1 色足した日に
/// ツリーと一覧で違う絵が出る。
///
/// [`res_id`](SectionListingIcon::res_id) は静的な対応表 [`section_listing_svg_id`] から、
/// [`tint`](SectionListingIcon::tint) はテーマと設定を織り込んだ
/// [`TagState::icon_tint_for_location`](crate::presentation::itemviews::tag_badges::TagState::icon_tint_for_location)
/// から引く。**クラウドの行は `tint` が `None` になる**（`tag://` 以外のパスは色を持たない）
/// ので、多色のブランドロゴを単色へ潰すことはない。
pub fn section_listing_icon(
    current: &VirtualPath,
    item_path: &str,
    tags: &crate::presentation::itemviews::tag_badges::TagState,
) -> Option<SectionListingIcon> {
    let res_id = section_listing_svg_id(current, item_path)?;
    Some(SectionListingIcon {
        res_id,
        tint: tags.icon_tint_for_location(item_path),
    })
}

/// その一覧が [`section_listing_svg_id`] の対象になりうるか（**行を見ずにカレントだけで決まる**）。
///
/// 行ごとの判定より前に 1 度だけ引くための入口。通常のフォルダーでは偽になるので、10 万件の
/// 一覧で全行を舐めずに済む（アイコン適用は列挙のたびに走るホットパス, #1266）。
///
/// 定義を [`section_listing_svg_id`] と**同じ述語の組**から導くので、片方だけ増えることはない。
pub fn is_section_listing(current: &VirtualPath) -> bool {
    is_cloud_root(current) || is_tag_root(current)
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

/// **実体のフォルダーでない一覧**か——別の場所にある実体を並べて見せているだけで、そこに
/// 物を置けず、配下も同じ `FileSystem` では列挙できない場所（#2289）。
///
/// 「その一覧を 1 つのフォルダーの木として扱う」操作は、ここが真の場所を**どちら側にも**
/// 据えられない。利用者は 3 つあり、除外集合を食い違わせないためにこの 1 つを見る:
/// - サブツリー一括適用（#485・[`supports_apply_view_props`]）: 走査は開始時の `FileSystem`
///   を子孫にも使い続けるため、ルート以外を `PathNotFound` にする疑似 FS を起点にすると直下で
///   破綻し、子孫を全置換だけしてサブツリーには適用しない不整合が起きる。
/// - フォルダーの同期（#940 / #2256）: 同期元にすると配下が列挙できずコピーが必ず失敗するのに、
///   ミラーの削除（実行は削除が先）だけは同期先で成立する（`pinned://` で実測）。
/// - フォルダー比較マーク（#861 / #2283）: 相手を名前で引くが、並んでいる名前は別々の場所の
///   ものなので突き合わせに意味が無い（同名は索引で 1 件に畳まれる）。
///
/// 対象:
/// - 合成ビュー（`search://` / `tag://{id}`、[`VirtualPath::is_synthetic_view`]）。
/// - セクション見出し（`home://` / `pinned://` / `tag://` / `drives://` / `cloud://` / `wsl://`）:
///   `SectionRootFileSystem` はルート以外を `PathNotFound` にする。判定はスキームレジストリ
///   （`is_section_root`）へ委ねるので、セクションが増えてもここは変更不要（#658）。
/// - 合成ルート（`onedrive-root://` / `sharepoint-root://` / `sharepoint-site://{url}` /
///   各クラウドサービスルート・OneDrive ログインプレースホルダー）: 子で実 FS へ切り替わるため、
///   開始時の疑似 FS ではルート/site 以外（実ドライブ/ライブラリ URL）を列挙できない。
/// - ごみ箱（Shell の RecycleBin）: 元の場所がばらばらの削除済み項目を並べた一覧。
/// - ファイルシステムでない Shell 名前空間（PC・コントロールパネル・ネットワーク・ライブラリ、
///   `SFGAO_FILESYSTEM` を持たないもの。#2298）: 並ぶのはドライブやアプレットで、その名前を
///   実フォルダーの名前と突き合わせる意味が無く、一括適用は子（`C:\` 等）から全ドライブを走査する。
///   `shell:SendTo` のように実フォルダーへ解決する Shell は含まない。判定は COM を 1 回呼ぶ
///   （[`shell_location_is_filesystem`](crate::infrastructure::shell_filesystem::shell_location_is_filesystem)、
///   解決できなければ含む側）。
///
/// セクションや合成ルートの**配下の実体**（`C:\`・`\\wsl.localhost\Ubuntu`・実クラウド
/// フォルダー）は含まない。貼り付け・作成の宛先ガードはこちらでなく
/// [`VirtualPath::is_synthetic_view`] を見る（セクション見出しは `as_writable()` が `None`
/// なので通常の書き込みガードが受け持つ）。
pub fn is_non_folder_listing(vpath: &VirtualPath) -> bool {
    if vpath.is_synthetic_view() {
        return true;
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
            return true;
        }
    }
    if vpath.is_recycle_bin() {
        return true;
    }
    match vpath {
        VirtualPath::Shell(parsing_name) => {
            !crate::infrastructure::shell_filesystem::shell_location_is_filesystem(parsing_name)
        }
        _ => false,
    }
}

/// 現在フォルダーがサブツリー一括適用（#485・`ApplyViewPropsJob`）の対象にできる
/// 「実ディレクトリツリー」か。対象外の集合と理由は [`is_non_folder_listing`] が持つ。
pub fn supports_apply_view_props(vpath: &VirtualPath) -> bool {
    !is_non_folder_listing(vpath)
}

/// 操作対象（マーク、無ければカーソル行。#2424）の要約（#680）。`..` を除く件数、ファイルのみの
/// サイズ合計、ファイルを 1 つ以上含むか。フォルダーはサイズに含めない（Explorer 準拠・再帰計算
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
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;

    // 問い合わせ先はドライブルートへ丸めず**現在パスそのもの**なので、`MAX_PATH`(260) 超の
    // フォルダーを開いているとここへ長パスが来る。実測: 300 文字の実在ディレクトリで通常形式は
    // `ERROR_PATH_NOT_FOUND`、`\\?\` 付きは成功（#1327）。失敗すると容量表示が黙って消える。
    // 異常名のフォルダーでも同じ症状になるので `existing_item_wide` を通す（#1719）。
    let wide = crate::infrastructure::win32_path::existing_item_wide(path);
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

/// パスが在るかの 3 値（#1198）と、その `GetFileAttributesW` 版の探針。
///
/// 定義は [`infrastructure::local_filesystem::query`](crate::infrastructure::local_filesystem::query)
/// 側（#2140 で移設）。`LocalFileSystem::try_exists` が同じ振り分けを使うので、infrastructure →
/// presentation の依存を作らないよう実体をあちらへ置き、ここは名前だけ残している。
pub use crate::infrastructure::local_filesystem::query::{PathPresence, path_presence};

/// ファイルシステム呼び出しの失敗を [`PathPresence`] へ振り分ける（#1310）。
///
/// [`presence_from_error`](crate::infrastructure::local_filesystem::query::presence_from_error)
/// のクラウド／接続型 FS 版。あちらが Win32 の失敗コードを見るのに対し、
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
    // 「解決を経ずに掴んでいた」という包み（#1802）は素性であって理由ではない。剥がしてから
    // 振り分けないと、同じ失敗がタブ経由のときだけ「判定不能」に化ける。
    match err.root_cause() {
        AppError::PathNotFound(_) => PathPresence::Missing,
        _ => PathPresence::Unknown,
    }
}

/// `fs` にとって `path` が在るか（#1310）。[`path_presence`] のファイルシステム版。
///
/// 判定は [`FileSystem::try_exists`](crate::domain::file_system::FileSystem::try_exists) に
/// 寄せる（#2164）。「確かに無い」を決める規則——`PathNotFound` だけを `Ok(false)` にし、
/// 通信断・認証切れは `Err` で上げる——は #2139 で各 FS の `try_exists` に集約されており、
/// `get_item` の失敗をここで振り分け直すと同じ規則の写しが 2 か所になる（Dropbox の 409
/// `path/not_found`・FTP 550 の慣用句のような判別を足すたびに、もう片方へ効いているかを
/// 別に数えることになる）。`Ok(false)` が `Missing`、`Err` は [`presence_from_app_error`] で
/// 振り分ける（`Unresolved` 剥がしを含めて `Missing` は `PathNotFound` だけ）。
///
/// `get_item` と違い、`search://` は基底フォルダーの、`tag://{id}` はタグ定義の、書庫内は
/// provider の `exists` の答えになる——どれも「その場所自身が必ず在る」ではなく実在を測る。
///
/// **ネットワーク往復を伴うので UI スレッドから呼ばないこと。** クラウド FS の `try_exists` は
/// `block_on_async` で同期 HTTP になる（#1198 / #1206 で潰した禁じ手そのもの）。
pub fn fs_path_presence(
    fs: &dyn crate::domain::file_system::FileSystem,
    path: &crate::domain::virtual_path::VirtualPath,
) -> PathPresence {
    match fs.try_exists(&path.fs_boundary_path()) {
        Ok(true) => PathPresence::Present,
        Ok(false) => PathPresence::Missing,
        Err(e) => presence_from_app_error(&e),
    }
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

    /// 「解決を経ずに掴んでいた」包み（#1802）は素性であって理由ではない。剥がしてから
    /// 振り分けないと、**同じ失敗がタブ経由のときだけ別の分岐へ行く**——`PathNotFound` が
    /// 「判定不能」に化けて祖先へのフォールバックが効かなくなる側と、未ログインが「消えた」に
    /// 化けて表示中フォルダーから飛ばされる側の、両方が起こりうる。
    #[test]
    fn presence_from_app_error_looks_through_the_unresolved_wrapper() {
        use crate::domain::error::AppError;
        use std::sync::Arc;

        assert_eq!(
            presence_from_app_error(&AppError::Unresolved(Arc::new(AppError::PathNotFound(
                "gdrive://id3".into()
            )))),
            PathPresence::Missing
        );
        assert_eq!(
            presence_from_app_error(&AppError::Unresolved(Arc::new(AppError::DropboxError(
                "Dropbox is not configured or not logged in".into()
            )))),
            PathPresence::Unknown
        );
    }

    /// `try_exists` と `get_item` の答えを別々に差し替えられる最小の FS（#2164）。
    /// 片方だけを見ていることを固定するために両方を持つ。
    struct SplitFs {
        try_exists: fn() -> Result<bool, crate::domain::error::AppError>,
        get_item: fn() -> Result<FileItem, crate::domain::error::AppError>,
    }
    impl crate::domain::file_system::FileSystem for SplitFs {
        fn list_directory(
            &self,
            _: &std::path::Path,
            _: &mut dyn crate::domain::file_system::ListingSink,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), crate::domain::error::AppError> {
            unimplemented!()
        }
        fn exists(&self, path: &std::path::Path) -> bool {
            self.try_exists(path).unwrap_or(false)
        }
        fn try_exists(&self, _: &std::path::Path) -> Result<bool, crate::domain::error::AppError> {
            (self.try_exists)()
        }
        fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
            Ok(vec![])
        }
        fn get_item(
            &self,
            _: &std::path::Path,
        ) -> Result<FileItem, crate::domain::error::AppError> {
            (self.get_item)()
        }
    }

    fn some_item() -> Result<FileItem, crate::domain::error::AppError> {
        Ok(FileItem::new(
            "x".to_string(),
            PathBuf::from("x"),
            FileType::Directory,
            0,
            None,
            0,
        ))
    }

    /// 判定は `try_exists` の答えで、`get_item` の成否ではない（#2164）。`search://` の
    /// `get_item` は無条件に成功し、書庫内の無いエントリは `ArchiveError` になる——`get_item`
    /// を見る形へ戻す変異は、前者を `Present`、後者を `Unknown` にしてここで落ちる。
    #[test]
    fn fs_path_presence_follows_try_exists_not_get_item() {
        use crate::domain::error::AppError;
        let path = VirtualPath::from_string("gdrive://root/gone");

        let item_ok_but_gone = SplitFs {
            try_exists: || Ok(false),
            get_item: some_item,
        };
        assert_eq!(
            fs_path_presence(&item_ok_but_gone, &path),
            PathPresence::Missing
        );

        let item_fails_but_present = SplitFs {
            try_exists: || Ok(true),
            get_item: || Err(AppError::ArchiveError("Path not found in archive".into())),
        };
        assert_eq!(
            fs_path_presence(&item_fails_but_present, &path),
            PathPresence::Present
        );
    }

    /// `try_exists` の `Err` は「分からない」＝在る側（#2164）。`Err` を `Missing` に畳む変異と、
    /// `exists()`（`Err` を `false` に畳む互換形）へ戻す変異の両方で落ちる。
    #[test]
    fn fs_path_presence_keeps_try_exists_failures_unknown() {
        use crate::domain::error::AppError;
        let path = VirtualPath::from_string("gdrive://root/gone");
        let failures: [fn() -> Result<bool, AppError>; 4] = [
            || Err(AppError::Io(std::io::Error::from_raw_os_error(59))),
            || Err(AppError::Unauthorized),
            || Err(AppError::DropboxError("timed out".into())),
            || Err(AppError::ArchiveError("read failed".into())),
        ];
        for try_exists in failures {
            let fs = SplitFs {
                try_exists,
                get_item: some_item,
            };
            let presence = fs_path_presence(&fs, &path);
            assert_eq!(presence, PathPresence::Unknown, "{:?}", try_exists());
            assert!(!presence.is_missing(), "{:?}", try_exists());
        }
    }

    /// `try_exists` が理由ごと `Err` で返す包み（`UnresolvedFileSystem`、#2163）も
    /// `presence_from_app_error` と同じく剥がして振り分ける（#1802）。剥がしを落とす変異は
    /// 前半（`PathNotFound` 由来が `Unknown` に化ける）で落ちる。
    #[test]
    fn fs_path_presence_looks_through_the_unresolved_wrapper() {
        use crate::domain::error::AppError;
        use std::sync::Arc;
        let path = VirtualPath::from_string("gdrive://root/gone");

        let gone_behind_wrapper = SplitFs {
            try_exists: || {
                Err(AppError::Unresolved(Arc::new(AppError::PathNotFound(
                    "gdrive://id3".into(),
                ))))
            },
            get_item: some_item,
        };
        assert_eq!(
            fs_path_presence(&gone_behind_wrapper, &path),
            PathPresence::Missing
        );

        let logged_out_behind_wrapper = SplitFs {
            try_exists: || {
                Err(AppError::Unresolved(Arc::new(AppError::DropboxError(
                    "Dropbox is not configured or not logged in".into(),
                ))))
            },
            get_item: some_item,
        };
        assert_eq!(
            fs_path_presence(&logged_out_behind_wrapper, &path),
            PathPresence::Unknown
        );
    }

    /// `MAX_PATH`(260) を超える実在フォルダーを「消えた」と誤判定しないこと（PR#1204 レビュー指摘）。
    ///
    /// 通常形式のまま `GetFileAttributesW` へ渡すと 327 文字の実在ディレクトリで
    /// `ERROR_PATH_NOT_FOUND` が返る（実測）。それは `Missing` に振り分けられるコードなので、
    /// **健在なフォルダーから勝手に祖先へ飛ぶ**回帰になる。
    ///
    /// **この検査は環境に肩代わりされる。** 開発機のように `LongPathsEnabled=1` の機械では
    /// マニフェストの `longPathAware` だけで通ってしまうため、変換そのものの門番は
    /// `win32_path::paths_longer_than_max_path_are_always_converted` に置いてある（#1327）。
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

    /// `MAX_PATH` 超のフォルダーを開いていても容量を問い合わせられること（#1327）。
    ///
    /// 問い合わせ先はドライブルートへ丸めず**現在パスそのもの**なので、深いフォルダーへ
    /// 移動しただけでここへ長パスが来る。実測では通常形式が `ERROR_PATH_NOT_FOUND` を返し、
    /// 失敗は `None` ＝ **ステータスバーの容量表示が黙って消える**（エラーは出ない）。
    #[test]
    fn disk_free_total_answers_for_paths_longer_than_max_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let deep = crate::tests::long_paths::deep_dir(tmp.path());

        let deep_answer = disk_free_total(&deep);
        assert!(
            deep_answer.is_some(),
            "長いフォルダーで容量を問い合わせられること"
        );
        // 同じボリュームなので総容量は浅いパスと一致する（別のものを測っていない）。
        let shallow_answer = disk_free_total(tmp.path()).expect("浅いパスは従来どおり答える");
        assert_eq!(
            deep_answer.expect("deep").1,
            shallow_answer.1,
            "同じボリュームの総容量が一致すること"
        );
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
        crate::tests::i18n::init_i18n();

        // 実行環境の言語（en/ja）で語順・語彙が変わるため、文面ではなく**両方の整形済みサイズが
        // 現れること**を見る。
        let text = format_disk_free_total(1024 * 1024 * 1024, 4 * 1024 * 1024 * 1024);
        assert!(text.contains("1.0 GB"), "空きが落ちている: {text}");
        assert!(text.contains("4.0 GB"), "総容量が落ちている: {text}");
    }

    /// 同期・比較マーク・一括適用が共有する「実体のフォルダーでない一覧」（#2289）。上の
    /// `supports_apply_view_props` の各テストはこの述語の否定を見ているので、ここはそちらに
    /// 無い形——タグ集約と、配下の実体（ドライブルート・UNC）——と、同期・比較で新たに効く
    /// 代表（ピン留め・ごみ箱）を、2 つの述語が将来分かれても残るようこちらでも確かめる。
    #[test]
    fn test_is_non_folder_listing_covers_tag_views_but_not_real_children() {
        assert!(is_non_folder_listing(&VirtualPath::TagQuery {
            id: "red".to_string()
        }));
        assert!(is_non_folder_listing(&VirtualPath::from_string(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH
        )));
        // ごみ箱は同期・比較でも断る側（元の場所がばらばらの項目を並べた一覧）。
        assert!(is_non_folder_listing(&VirtualPath::Shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()
        )));
        // ファイルシステムでない Shell（PC・コントロールパネル）は断り、実フォルダーへ解決する
        // Shell（`shell:SendTo`）は受け付ける（#2298）。Shell を一律に断る形でも、見ない形でも落ちる。
        assert!(is_non_folder_listing(&VirtualPath::Shell(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()
        )));
        assert!(is_non_folder_listing(&VirtualPath::Shell(
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}".to_string()
        )));
        let send_to = VirtualPath::from_string("shell:SendTo");
        assert!(send_to.is_shell());
        assert!(!is_non_folder_listing(&send_to));
        // セクション「ドライブ」の子（`C:\`）や実フォルダーは一覧でなく実体。
        assert!(!is_non_folder_listing(&VirtualPath::from_physical(
            PathBuf::from(r"C:\")
        )));
        assert!(!is_non_folder_listing(&VirtualPath::from_physical(
            PathBuf::from(r"\\server\share\dir")
        )));
    }

    #[test]
    fn test_supports_apply_view_props_rejects_search_and_recycle_bin() {
        // 検索結果（一時ビュー）は対象外。
        let search = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\data"))),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(!supports_apply_view_props(&search));
        // ごみ箱（Shell の RecycleBin GUID）は対象外。
        let recycle = VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string());
        assert!(!supports_apply_view_props(&recycle));
    }

    /// 一括適用は PC（子が `C:\` 等の実ドライブになり全ドライブを走査する）では出さず、実フォルダーへ
    /// 解決する Shell（`shell:Personal`）では出す（#2298）。
    #[test]
    fn test_supports_apply_view_props_rejects_non_filesystem_shell_but_allows_real_shell_folders() {
        assert!(!supports_apply_view_props(&VirtualPath::Shell(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()
        )));
        assert!(supports_apply_view_props(&VirtualPath::from_string(
            "shell:Personal"
        )));
    }

    // ===== セクション見出しの行アイコン（#656 / #1318 / #1771） =====

    fn tag_root() -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH,
        ))
    }

    fn cloud_root() -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH,
        ))
    }

    /// 赤と青のタグを定義し、ライトテーマの色表を組んだ [`TagState`] を返す。
    fn tag_state_with_red_and_blue() -> (
        crate::presentation::itemviews::tag_badges::TagState,
        crate::domain::tag::TagId,
        crate::domain::tag::TagId,
    ) {
        use crate::application::tag_manager::TagManager;
        use crate::domain::config::AppConfig;
        use crate::domain::tag::TagColor;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};

        let store = std::sync::Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        let blue = store.create("あとで読む", TagColor::Blue).id;
        let state = TagState::new(store);
        state.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
        (state, red, blue)
    }

    /// タグの行は**同じ SVG を色違いで**焼く。res_id が同じで色が違う、という形でないと、
    /// 7 色ぶんの SVG を抱えるか、別タグが同じ絵になるかのどちらかになる（#1771）。
    #[test]
    fn tag_rows_share_res_id_but_differ_in_tint() {
        let (tags, red, blue) = tag_state_with_red_and_blue();
        let a = section_listing_icon(&tag_root(), &format!("tag://{red}"), &tags)
            .expect("タグの行はアイコンを持つ");
        let b = section_listing_icon(&tag_root(), &format!("tag://{blue}"), &tags)
            .expect("タグの行はアイコンを持つ");
        assert_eq!(
            a.res_id,
            crate::presentation::icon_helper::TAG_SECTION_SVG_RES_ID
        );
        assert_eq!(a.res_id, b.res_id, "値札の絵は 1 枚を共有する");
        assert!(a.tint.is_some() && b.tint.is_some());
        assert_ne!(a.tint, b.tint, "別タグが同じ色を引いている");
    }

    /// クラウドのブランドロゴは**単色に潰さない**。`tag://` 以外のパスは色を持たないので、
    /// 同じ決定点を通しても `tint` が付かない。
    #[test]
    fn cloud_rows_have_no_tint() {
        let (tags, _red, _blue) = tag_state_with_red_and_blue();
        let icon = section_listing_icon(&cloud_root(), "gdrive://root", &tags)
            .expect("クラウドの行はアイコンを持つ");
        assert_eq!(icon.tint, None);
        assert_eq!(
            Some(icon.res_id),
            crate::application::navigator::service_svg_id("gdrive://root")
        );
    }

    /// 対象外の一覧（通常のフォルダー）は行を見るまでもなく `None`。
    #[test]
    fn ordinary_listings_have_no_section_icon() {
        let (tags, red, _blue) = tag_state_with_red_and_blue();
        let current = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        assert_eq!(
            section_listing_icon(&current, &format!("tag://{red}"), &tags),
            None
        );
    }
}
