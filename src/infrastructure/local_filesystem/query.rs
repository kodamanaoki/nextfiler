use crate::domain::archive_provider::is_archive_extension;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType, ListingSink, is_transparent_reparse_tag};
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::win32_path;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GetLastError, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FindClose, FindFirstFileW, FindNextFileW, GetFileAttributesW,
    GetLogicalDrives, GetLongPathNameW, INVALID_FILE_ATTRIBUTES, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

/// Win32 の GetLongPathNameW で 8.3 短縮名を長い名前へ展開する。ドライブレターは大文字へ揃える。
/// パスが存在しない場合など失敗時は入力をそのまま返す。
///
/// **大文字小文字の実表記化ではない**（#2264）。`GetLongPathNameW` が実表記へ置き換えるのは
/// **短い名前として一致した構成要素だけ**で、長い名前として一致した構成要素は入力の表記のまま
/// 返す（実測: `c:\tmp\nfcase2260` → `c:\tmp\nfcase2260`、`C:\TMP\NFCASE2260` →
/// `C:\tmp\NFCASE2260`）。実表記が要るなら [`real_case_path`] を使う。
///
/// **戻り値から `\\?\` を剥がす**（#1327）。verbatim を渡すと `GetLongPathNameW` は verbatim の
/// まま返してくる（実測: 300 文字のディレクトリで戻り値 304 文字）。この関数の戻り値は
/// `FileItem.path` や表示パスとしてアプリの中を流れるので、そこに接頭辞を混ぜると
/// **同じフォルダーが経路によって別の文字列になる**。
pub fn get_long_path_name(path: &Path) -> PathBuf {
    try_long_path_name(path).unwrap_or_else(|| path.to_path_buf())
}

/// [`get_long_path_name`] の本体。`GetLongPathNameW` が失敗したら `None`（＝パスが無い・届かない）。
fn try_long_path_name(path: &Path) -> Option<PathBuf> {
    // 相手は「アプリが手にしている実在の項目」なので `existing_item_wide`（#1719）。既定の
    // 変換だと `C:\dir\dotdir.` が隣の `dotdir` に解決され、**別のフォルダーの表記**を返す。
    let path_wide = win32_path::existing_item_wide(path);
    let mut result = unsafe {
        // None を渡すと必要なバッファサイズ（null 終端含む）を返す
        let needed = GetLongPathNameW(PCWSTR(path_wide.as_ptr()), None);
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u16; needed as usize];
        let written = GetLongPathNameW(PCWSTR(path_wide.as_ptr()), Some(&mut buf));
        if written == 0 || written >= needed {
            return None;
        }
        buf.truncate(written as usize);
        win32_path::strip_verbatim_prefix(&buf)
    };
    // GetLongPathNameW はドライブレターのケーシングを変更しないため、
    // "X:\" 形式のパス先頭を大文字に正規化する。
    uppercase_drive_letter(&mut result);
    Some(PathBuf::from(OsString::from_wide(&result)))
}

/// パスをファイルシステム上の実際の表記（大文字小文字・8.3 短縮名の展開）へ直す（#2264）。
///
/// [`get_long_path_name`] で 8.3 を展開したうえで、名前の構成要素を 1 つずつ `FindFirstFileW` で
/// 引き、ディレクトリエントリに記録された名前（`cFileName`）へ差し替える。
///
/// - **リンクの位置を保つ**。`FindFirstFileW` はリンクそのもののエントリを返すので、ジャンクション
///   やシンボリックリンクを経由するパスはリンクの名前のまま残る。`GetFinalPathNameByHandleW` を
///   使わないのはこのため（あちらは途中のリンクまで解決し、リンク先のパスを返す）。
/// - **`GetLongPathNameW` が失敗したら入力をそのまま返し、構成要素は引かない**。無いパスや
///   届かない共有で構成要素の数だけ問い合わせを重ねない（不達の NAS では 1 回ごとに数十秒
///   待つ）。途中まで実在するパスの前半だけを直すこともしない。
/// - 構成要素は `FindFirstFileW` へ**パターンとして**渡るが、ワイルドカード（`*` `?` `<` `>` `"`）を
///   含む入力はここまで来ない。`GetLongPathNameW` が成功した時点で全構成要素が実在する名前だと
///   確定しており、それらの文字はファイル名に現れない。そのうえで、差し替えるのは返った名前が
///   元の名前と**大文字小文字を除いて一致したときだけ**にしてある。
/// - 大文字小文字を区別するディレクトリ（`fsutil file setCaseSensitiveInfo`）に大小違いの同名が
///   並ぶ場合の答えは未実測（作成に管理者権限が要り測れていない）。
/// - 引けなかった構成要素（権限不足など）は元の表記のまま残して先へ進む。UNC のサーバー名・共有名と
///   ドライブのルートには触らない。
///
/// 構成要素ごとに問い合わせるので、**UI スレッドで呼ばない**（SMB では 1 構成要素ごとに往復する）。
pub fn real_case_path(path: &Path) -> PathBuf {
    use std::path::Component;

    let Some(long) = try_long_path_name(path) else {
        return path.to_path_buf();
    };
    let mut components = long.components().peekable();
    let mut rebuilt = PathBuf::new();
    // 先頭の Prefix / RootDir はそのまま積む（ドライブのルートや `\\server\share` は引けない）。
    while let Some(c) =
        components.next_if(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
    {
        rebuilt.push(c.as_os_str());
    }
    let names: Vec<&std::ffi::OsStr> = match components
        .map(|c| match c {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
    {
        Some(names) => names,
        // `.` / `..` が残っているパスは組み直さない（何を指すかをここで決めない）。
        None => return long,
    };
    for name in names {
        use std::os::windows::ffi::OsStrExt;
        rebuilt.push(name);
        let original: Vec<u16> = name.encode_wide().collect();
        if let Some(actual) = find_entry_name(&rebuilt)
            && actual != original
            && crate::infrastructure::path_identity::same_wide(&actual, &original)
        {
            rebuilt.set_file_name(OsString::from_wide(&actual));
        }
    }
    rebuilt
}

/// `path` の末尾の項目がディレクトリエントリに記録されている名前（UTF-16 のまま）。
fn find_entry_name(path: &Path) -> Option<Vec<u16>> {
    // `get_item` と同じく、異常名は名前そのものを指す形で引く（#1706 / #1719）。
    let path_wide = win32_path::existing_item_wide(path);
    let mut find_data = WIN32_FIND_DATAW::default();
    // SAFETY: `path_wide` は null 終端済みの UTF-16 列で、`find_data` は有効な書き込み先。
    unsafe {
        let handle = FindFirstFileW(PCWSTR(path_wide.as_ptr()), &mut find_data).ok()?;
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let _ = FindClose(handle);
    }
    let len = find_data
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(find_data.cFileName.len());
    Some(find_data.cFileName[..len].to_vec())
}

/// `X:\…` 形式のドライブレターを大文字へ揃える（UTF-16 のまま先頭 1 要素だけ触る）。
///
/// `String` を経由しないのは、未対サロゲートを含む名前がここで U+FFFD へ落ちないようにする
/// ため（#1563）。ドライブレターと `:` はどちらも ASCII なので、UTF-16 の先頭 2 要素を
/// 見れば判定できる（サロゲートペアの片割れと衝突しない）。
fn uppercase_drive_letter(path: &mut [u16]) {
    if path.len() >= 2
        && path[1] == u16::from(b':')
        && let Ok(letter) = u8::try_from(path[0])
        && letter.is_ascii_alphabetic()
    {
        path[0] = u16::from(letter.to_ascii_uppercase());
    }
}

/// 1 回の `sink.push_batch` で渡すエントリ数。巨大ディレクトリでも全件スキャンの完了を
/// 待たずに逐次表示でき、かつバッチ境界でキャンセルを確認できる粒度。
const LISTING_BATCH_SIZE: usize = 256;

/// `FindFirstFileW` の失敗が「一致するものが無かった」を指すか。
///
/// **これは「パスが存在しない」とは別物**。`FindFirstFileW` は、ドライブのルート
/// （実測: `FindFirstFileW(r"C:\")` は `ERROR_FILE_NOT_FOUND`。#1620）や、実在するのに
/// パターンに 1 件も当たらない場合にも同じコードを返す。不在を名乗るには
/// [`try_exists`] が `Ok(false)` と答えるところまで確かめる必要がある。
///
/// 比較を [`win32_error_codes::win32_code`] 経由にしているのが要点で、以前はここが
/// `e.code().0 as u32` を `2` / `3` と比べていた。`Error::code()` が返すのは HRESULT
/// （`0x80070002` / `0x80070003`）なので**この比較は永久に偽**であり、
/// [`AppError::PathNotFound`] の枝も「空ディレクトリ」の枝も丸ごと死んでいた（#1673）。
fn is_no_match(error: &windows::core::Error) -> bool {
    matches!(
        win32_error_codes::win32_code(error),
        Some(code) if code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PATH_NOT_FOUND.0
    )
}

/// 分類に当たらなかった失敗を [`AppError::Io`] へ写す。
///
/// Win32 コードが取れるときは**それで** [`std::io::Error`] を組む。`windows::core::Error`
/// をそのまま `into()` すると HRESULT が OS エラー番号として残り、利用者には
/// `os error -2147024891` のような値が出る（#1673 の症状はこの形だった）。
fn to_io_error(error: &windows::core::Error) -> AppError {
    match win32_error_codes::win32_code(error) {
        Some(code) => AppError::Io(std::io::Error::from_raw_os_error(code as i32)),
        None => AppError::Io(error.clone().into()),
    }
}

/// `FindFirstFileW` が失敗した列挙を締める。
///
/// `Err` と `INVALID_HANDLE_VALUE` の 2 経路から呼ぶ。**判定を 2 か所に割ると、片方だけ
/// 直しても検査が緑になる**ので 1 本にまとめてある（#1673）。
fn finish_failed_listing(
    error: &windows::core::Error,
    path: &Path,
    batch: Vec<FileItem>,
    sink: &mut dyn ListingSink,
) -> Result<(), AppError> {
    if is_no_match(error) {
        // 不在の判定は [`try_exists`] で行う。`Path::exists()` は通常名前空間で解決するので、
        // 列挙が「その名前のフォルダーは無い」と言っているのに**隣を見て「在る」と答える**
        // ——`C:\foo.\bar` が実在する `C:\foo\bar` に解決される形で、症状は
        // 「存在しないフォルダーが空フォルダーとして開く」になる（#1719）。
        return finish_no_match_listing(error, path, try_exists(path), batch, sink);
    }
    // その他のエラー（アクセス拒否など）はエラーとして返す
    Err(to_io_error(error))
}

/// 「一致無し」で終わった列挙を、パスの存在確認の答え `presence` で締める（#2140）。
///
/// `PathNotFound` は上流で「確かに無い」と読まれるので、名乗るのは `Ok(false)`（＝ `Missing`）
/// のときだけ。`Err`（判定不能。NAS の瞬断など）は列挙側のエラーのまま返す——ここを
/// 「`Ok(false)` 以外は空ディレクトリ」と一括りにすると、瞬断が「`..` だけの空フォルダーが正常に
/// 開いた」という無音の結果になる（#1719 が潰した見え方。セルフレビュー high）。
///
/// 存在確認を引数にしてあるのは、`Err` を実ファイルシステムでは作れない（`FindFirstFileW` の
/// 「一致無し」と `GetFileAttributesW` の失敗が 2 呼び出しの間で割れる必要がある）ため。
fn finish_no_match_listing(
    error: &windows::core::Error,
    path: &Path,
    presence: Result<bool, AppError>,
    batch: Vec<FileItem>,
    sink: &mut dyn ListingSink,
) -> Result<(), AppError> {
    match presence {
        Ok(false) => Err(AppError::PathNotFound(path.display().to_string())),
        Err(_) => Err(to_io_error(error)),
        Ok(true) => {
            // 空ディレクトリ: 蓄積済みの ".." だけを渡して完了する
            sink.push_batch(batch);
            Ok(())
        }
    }
}

pub fn list_directory(
    path: &Path,
    sink: &mut dyn ListingSink,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    // ドライブ相対パス（`X:`）で呼ばれると、列挙パターンは `X:\*`（ルート絶対）なのに
    // 項目パスは `X:name`（ドライブ相対）になり、一覧の中で解釈が食い違う。プレフィックス
    // （ドライブレター / UNC）を持つパスだけ正規化して解釈を単一化する（#958）。
    //
    // プレフィックスの無い相対パス（`.` / `..` / `..\foo`）はプロセスのカレント
    // ディレクトリ基準という意味を持ち、`normalize_path_buf` の `.` / `..` 解決は
    // その基準を失わせる（`..\foo` → `foo`）。触らずにそのまま通す。
    let path = match path.components().next() {
        Some(std::path::Component::Prefix(_)) => {
            crate::domain::virtual_path::normalize_path_buf(path)
        }
        _ => path.to_path_buf(),
    };

    // パスの各コンポーネントを検証（既に在る場所を開くので、名前の形では弾かない。#1706）
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            validation::validate_existing_path_component(&name.to_string_lossy())?;
        }
    }

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));

    let mut batch: Vec<FileItem> = Vec::with_capacity(LISTING_BATCH_SIZE);

    if let Some(parent) = path.parent() {
        batch.push(FileItem::new(
            "..".to_string(),
            parent.to_path_buf(),
            FileType::ParentDir,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        ));
    }

    // 列挙パターン（`<dir>\*`）は UTF-16 のまま組む。`String` を挟むと、フォルダー名側に
    // 未対サロゲートがあるときに存在しないディレクトリを列挙しにいく（#1563）。`\\?\` を
    // 付けるのは `MAX_PATH` 超のフォルダーで `FindFirstFileW` が `ERROR_PATH_NOT_FOUND` に
    // なるため（#1327）と、異常名のフォルダーで**隣の中身が返る**のを避けるため（#1719）。
    // **項目のパスは変換前の `path` から組む**ので、一覧に接頭辞は出ない。
    let pattern_wide = win32_path::existing_dir_enum_pattern(&path);
    let mut find_data = WIN32_FIND_DATAW::default();

    unsafe {
        let handle = match FindFirstFileW(PCWSTR(pattern_wide.as_ptr()), &mut find_data) {
            Ok(h) => h,
            Err(e) => return finish_failed_listing(&e, &path, batch, sink),
        };

        if handle == INVALID_HANDLE_VALUE {
            let e = windows::core::Error::from_thread();
            return finish_failed_listing(&e, &path, batch, sink);
        }

        loop {
            let len = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let name_wide = &find_data.cFileName[0..len];
            // 表示名は `String`（妥当な UTF-16 でない名前は U+FFFD になる）だが、パスは
            // **表示名からではなく元の UTF-16 から**組む。`String` 経由のパスは実在しない
            // ものになり、その項目に対する操作が全滅する（#1563）。
            let name = String::from_utf16_lossy(name_wide);

            if name != "." && name != ".." {
                let is_directory = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let is_reparse_point = (find_data.dwFileAttributes
                    & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
                    != 0;

                let file_type = classify_file_type(
                    is_directory,
                    is_reparse_point,
                    find_data.dwReserved0,
                    &name,
                );

                let size =
                    ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
                let last_modified = filetime_to_system_time(find_data.ftLastWriteTime);
                // 作成日時（#1500）は同じ `WIN32_FIND_DATAW` に既に載っているので、追加の
                // I/O もハンドルも要らない。FAT 等で未設定なら 0 が入り、
                // `filetime_to_system_time` が `None` を返す。
                let created = filetime_to_system_time(find_data.ftCreationTime);
                let full_path = path.join(OsString::from_wide(name_wide));
                // reparse tag（#1481）は同じ `WIN32_FIND_DATAW.dwReserved0` から追加 I/O 無しで
                // 取る。reparse 属性が立っているときだけ有効な値。
                let reparse_tag = if is_reparse_point {
                    find_data.dwReserved0
                } else {
                    0
                };

                batch.push(
                    FileItem::new(
                        name,
                        full_path,
                        file_type,
                        size,
                        last_modified,
                        find_data.dwFileAttributes,
                    )
                    .with_created(created)
                    .with_reparse_tag(reparse_tag),
                );

                // バッチが満ちたら逐次配信する。境界でキャンセルを確認し、
                // セットされていれば FindClose 後に中断する。
                if batch.len() >= LISTING_BATCH_SIZE {
                    if is_cancelled() {
                        let _ = FindClose(handle);
                        return Err(AppError::OperationCancelled);
                    }
                    sink.push_batch(std::mem::take(&mut batch));
                    batch.reserve(LISTING_BATCH_SIZE);
                }
            }

            if FindNextFileW(handle, &mut find_data).is_err() {
                break;
            }
        }
        let _ = FindClose(handle);
    }

    if is_cancelled() {
        return Err(AppError::OperationCancelled);
    }
    sink.push_batch(batch);
    Ok(())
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
pub(crate) fn presence_from_error(code: u32) -> PathPresence {
    use windows::Win32::Foundation::{ERROR_INVALID_DRIVE, ERROR_INVALID_NAME};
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

/// 名前そのものを指す形で `GetFileAttributesW` を呼ぶ（#1706 / #1719 / #2140）。
///
/// 選び分け（異常名なら `exact_wide`、それ以外は `file_api_wide`。`MAX_PATH` 超は
/// `file_api_wide` 側で `\\?\` 化）は [`win32_path::existing_item_wide`] に一本化してある。
/// 成功は `Ok(属性)`、失敗は `Err(GetLastError)`。未準備メディアや切断済みマップドライブを
/// 含み得るので [`with_fail_critical_errors`]（[`crate::infrastructure::drives_root_filesystem::with_fail_critical_errors`]）
/// で包む。
fn probe_attributes(path: &Path) -> Result<u32, u32> {
    let wide = win32_path::existing_item_wide(path);
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        if attrs != INVALID_FILE_ATTRIBUTES {
            Ok(attrs)
        } else {
            Err(unsafe { GetLastError() }.0)
        }
    })
}

/// [`probe_attributes`] の結果を「確認済みで無い」だけ `false` に畳んだ形へ変換する（#2140）。
///
/// `Err` は「分からない」——`bool` に畳む側（[`exists`]）だけが `false` にする。ここで
/// `Unknown` を `Ok(false)` に畳んでしまうと、NAS の瞬断が「パスが見つかりません」に化けて
/// Undo の対象照合（`targets_present`）とタグの掃除が「実体なし」と誤認する（#2140 の欠陥そのもの）。
pub(crate) fn exists_from_probe(probe: Result<u32, u32>) -> Result<bool, AppError> {
    match probe {
        Ok(_) => Ok(true),
        Err(code) => match presence_from_error(code) {
            PathPresence::Present => Ok(true),
            PathPresence::Missing => Ok(false),
            PathPresence::Unknown => {
                Err(AppError::Io(std::io::Error::from_raw_os_error(code as i32)))
            }
        },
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
/// エラーモードは**スレッドごと**の設定なので、呼ぶスレッドの中で包む必要がある
/// （[`probe_attributes`] が引き受ける）。
///
/// `MAX_PATH`(260) 超のパス（`\\?\` 化しないと err=3＝`Missing` に化ける。#1198 / #1327）や
/// 異常名（末尾ピリオド / スペース。#1719）は [`win32_path::existing_item_wide`] が形式の
/// 選び分けごと引き受ける。
pub fn path_presence(path: &Path) -> PathPresence {
    match probe_attributes(path) {
        Ok(_) => PathPresence::Present,
        Err(code) => presence_from_error(code),
    }
}

/// パスが実在するかを、**分からなかった場合を `Err` で返す**形で確かめる（#2140）。
///
/// [`FileSystem::try_exists`](crate::domain::file_system::FileSystem::try_exists) の
/// `LocalFileSystem` 側の実体。NAS の瞬断（`ERROR_BAD_NETPATH`(53) /
/// `ERROR_NETNAME_DELETED`(64) / `ERROR_BAD_NET_NAME`(67) / `ERROR_SEM_TIMEOUT`(121) 等）を
/// `Ok(false)` へ畳むと、`targets_present` が Undo 履歴のレコードを恒久的に破棄したり、
/// タグ掃除が接続が戻れば見えるはずのタグを「実体なし」と数えて捨てたりする（#2140）。
///
/// パスとして成立しない成分（禁止文字・制御文字）を含むものは照会せず `Ok(false)` を返す。
/// **異常名（末尾ピリオド / スペース・予約デバイス名）はここで弾かない**（#1706）。実在するのに
/// 「無い」と答えると、その項目に対する操作が上位で全部前提から崩れる。
pub fn try_exists(path: &Path) -> Result<bool, AppError> {
    let has_invalid_component = path.components().any(|component| {
        if let std::path::Component::Normal(name) = component {
            validation::validate_existing_path_component(&name.to_string_lossy()).is_err()
        } else {
            false
        }
    });

    if has_invalid_component {
        return Ok(false);
    }
    exists_from_probe(probe_attributes(path))
}

/// パスが実在するか。[`try_exists`] の `Err`（判定不能）を `false` へ畳んだ互換形。
///
/// 呼び出し元の大半（書き込み先の空き判定・一意名の生成など）は「分からない」を「無い」側へ
/// 丸めても後戻りできる動作しかしないので `bool` のままでよい——「無い」を根拠に後戻りできない
/// 動作（表示中フォルダーを畳んで祖先へ飛ぶ、Undo 履歴を破棄する、タグを掃除する）をする側
/// だけが [`try_exists`] を直接使い、`Err` を在る側に倒す。
///
/// # 元は `Path::exists()`（`CreateFileW`）だった（#1198 実測）
///
/// SMB ではハンドルを開く分だけ実 I/O になり、マップネットワークドライブで
/// **13.5s / 20.4s / 27.3s / 47.6s** の周期的なブロックを計測した。`GetFileAttributesW`
/// （属性照会のみ、ハンドルを開かない）へ置き換えると全サンプルが 1ms 未満になった。
///
/// **意味が変わる唯一の点**: dangling symlink / ジャンクションで、`Path::exists()` はリンク先
/// を辿って解決できなければ `false` を返していたが、`GetFileAttributesW` はリンク自身を見るので
/// `true` を返す。一覧（`FindFirstFileW`）に出ている項目である以上「在る」という答えのほうが
/// ファイラーとしては正しい。
///
/// std の `Path::exists()` が暗黙に引き受けていた残りの面（#1198 で 4 回取りこぼした）は
/// `win32_path::existing_item_wide` が担う: `MAX_PATH` 超は `\\?\` 化、未対サロゲートは
/// UTF-16 のまま扱う、`.`/`..` を含むパスは verbatim 化せず通常名前空間の解決に任せる、
/// 末尾ピリオド/スペースは名前そのものを指す verbatim 形へ切り替える。
pub fn exists(path: &Path) -> bool {
    try_exists(path).unwrap_or(false)
}

pub fn list_drives() -> Result<Vec<String>, AppError> {
    let mut drives = Vec::new();
    unsafe {
        let bitmask = GetLogicalDrives();
        if bitmask != 0 {
            for i in 0..26 {
                if (bitmask >> i) & 1 == 1 {
                    let drive_letter = (b'A' + i) as char;
                    drives.push(format!("{}:\\", drive_letter));
                }
            }
        }
    }
    Ok(drives)
}

/// 一覧（[`list_directory`]）と単項目取得（[`get_item`]）が共有する種別の分類（#2402）。
///
/// 中身を透過的に読める reparse tag（重複除去・WOF・Cloud Files。
/// [`is_transparent_reparse_tag`]）のファイルは実体として読めるので `FileType::File` にする。
/// リンク型（`Symlink`）にすると、走査・コピーが「リンクなので辿らない／複製する」側へ倒れて
/// 重複除去ファイルの中身を落とす。`Archive` 判定は reparse より前に置いたまま。
/// `tag` は reparse 属性が立っているときだけ意味を持つ（`dwReserved0`）。
fn classify_file_type(
    is_directory: bool,
    is_reparse_point: bool,
    tag: u32,
    name: &str,
) -> FileType {
    if is_directory {
        FileType::Directory
    } else if is_archive_extension(name) {
        FileType::Archive
    } else if is_reparse_point && !is_transparent_reparse_tag(tag) {
        FileType::Symlink
    } else {
        FileType::File
    }
}

pub fn get_item(path: &Path) -> Result<FileItem, AppError> {
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            validation::validate_existing_path_component(&name.to_string_lossy())?;
        }
    }
    // 異常名は通常名前空間では別のものに解決される（`C:\dir\CON.` は実在する `CON` を指す）ので、
    // 名前そのものを指す形で照会する（#1706）。選び分けは `existing_item_wide` が持つ（#1719）。
    let path_wide = win32_path::existing_item_wide(path);
    let mut find_data = WIN32_FIND_DATAW::default();

    unsafe {
        // 不在は [`AppError::PathNotFound`] として分類する（#1673）。ただし
        // [`is_no_match`] のとおりコードだけでは不在と言い切れず、実在するドライブの
        // ルートもここへ来る（#1620）。`PathNotFound` はコードベース全体で「確かに無い」の
        // 契約（`exists_from_lookup` / `presence_from_app_error` がそれだけを「無い」に写す。
        // 後戻りできない動作——表示中のフォルダーから離れる・タグを掃除する——の根拠になる）
        // なので、判定不能なものに名乗らせない。`exists()` が真なら [`AppError::Io`]
        // （＝判定不能な「在る側」）のままにする。
        let handle = match FindFirstFileW(PCWSTR(path_wide.as_ptr()), &mut find_data) {
            Ok(h) => h,
            Err(e) => {
                // `PathNotFound` は上流で「確かに無い」と読まれるので、名乗るのは確実に
                // `Ok(false)`（＝ `Missing`）のときだけ。`Err`（判定不能）は元のエラーのまま
                // 返す（#2140）。
                if is_no_match(&e) && matches!(try_exists(path), Ok(false)) {
                    return Err(AppError::PathNotFound(path.display().to_string()));
                }
                return Err(to_io_error(&e));
            }
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }
        let _ = FindClose(handle);

        let len = find_data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(find_data.cFileName.len());
        let name = String::from_utf16_lossy(&find_data.cFileName[0..len]);

        let is_directory = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_reparse_point = (find_data.dwFileAttributes
            & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
            != 0;

        let file_type =
            classify_file_type(is_directory, is_reparse_point, find_data.dwReserved0, &name);

        let size = ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
        let last_modified = filetime_to_system_time(find_data.ftLastWriteTime);
        // 作成日時（#1500）。一覧と同じ `WIN32_FIND_DATAW` から追加 I/O 無しで取る。
        let created = filetime_to_system_time(find_data.ftCreationTime);

        Ok(FileItem::new(
            name,
            path.to_path_buf(),
            file_type,
            size,
            last_modified,
            find_data.dwFileAttributes,
        )
        .with_created(created)
        .with_reparse_tag(if is_reparse_point {
            find_data.dwReserved0
        } else {
            0
        }))
    }
}

/// フォルダーを**直接** stat した最終更新日時（#2327）。
///
/// **一覧（`FindFirstFileW` / `NtQueryDirectoryFile`）や [`get_item`] が返す値とは食い違う**
/// ことがローカル NTFS で実測されている: 子フォルダー B の直下へファイルを追加しても、親を
/// 列挙したときに載る B の更新日時は**無期限に古いまま**（60 秒待っても動かない）。
/// `get_item`（`FindFirstFileW` 一本）も一覧と同じ古い値を返す。`GetFileAttributesExW` で
/// **B 自身を直接 stat する**（`.NET Directory.GetLastWriteTimeUtc` と同じ経路）か、B の中身を
/// 一度列挙すると、その時点で一覧側の値も追いつく。追いついても、親の非再帰監視
/// （`ReadDirectoryChangesW`）には通知が出ない。
///
/// **UI スレッドから呼ばない。** `GetFileAttributesExW` も他の Win32 メタデータ API と同じく
/// 到達不能な NAS で数十秒ブロックしうる（#1198。`Path::exists()` の実測）。呼び出しは
/// 背景スレッド（`FolderSizeJob`・キャッシュの陳腐化確認）からに限る。
pub fn direct_modified(path: &Path) -> Option<std::time::SystemTime> {
    use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard};

    let path_wide = win32_path::existing_item_wide(path);
    let mut data = windows::Win32::Storage::FileSystem::WIN32_FILE_ATTRIBUTE_DATA::default();
    unsafe {
        GetFileAttributesExW(
            PCWSTR(path_wide.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut core::ffi::c_void,
        )
        .ok()?;
    }
    filetime_to_system_time(data.ftLastWriteTime)
}

/// ファイル 1 件の**ディスク占有サイズ**とハードリンクの同一性を求める（#1481）。
///
/// 正しい占有値が取れるのは、**属性だけで開いたハンドルの
/// `GetFileInformationByHandleEx(FileStandardInfo).AllocationSize`** だけ（C: NTFS 4KiB で実測）。
/// ディレクトリ列挙（`FindFirstFileW` 等）の AllocationSize は WOF 圧縮などで 0 と嘘をつき、
/// ハードリンクの片側では古い値のままになる。実測: 通常 200000B→200704、NTFS 圧縮→16384、
/// WOF 圧縮→16384、スパース→0、OneDrive のオンライン専用→0。
///
/// - **最初は `FILE_FLAG_OPEN_REPARSE_POINT` を付けない。** 付けると WOF 圧縮ファイルの値が
///   取れなくなる。ただし AppExecLink（`%LOCALAPPDATA%\Microsoft\WindowsApps\*.exe`、
///   tag 0x8000001B）のように reparse を解決できないファイルは `ERROR_CANT_ACCESS_FILE` で
///   開けないので、「無い」系以外で失敗したときに限り `FILE_FLAG_OPEN_REPARSE_POINT` を足して
///   1 回だけ開き直し、reparse point 自体の占有（実測 0）を取る。
/// - 属性だけの（`FILE_READ_ATTRIBUTES`）オープンはクラウドのプレースホルダーを**実体化しない**
///   （OneDrive で実測。ダウンロードが走らない）。
/// - `link_id` は `NumberOfLinks > 1` のときだけ `FileIdInfo` から採る（ボリュームのシリアル,
///   128-bit FileId）。`FileIdInfo` を返さない FS（一部の NAS）や全ゼロのときは `None`
///   （重複を除けず、リンクは名前ごとに数える）。
///
/// **UI スレッドから呼ばない。** ハンドルを開くので到達不能な NAS で数十秒ブロックしうる
/// （#1198）。呼び出しは背景スレッド（`FolderSizeJob`）からに限る。
pub fn file_allocation(
    path: &Path,
) -> Result<crate::application::folder_size::FileAllocation, AppError> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_STANDARD_INFO, FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx,
        OPEN_EXISTING,
    };
    use windows::core::Owned;

    let path_wide = win32_path::existing_item_wide(path);
    unsafe {
        let open = |flags| {
            CreateFileW(
                PCWSTR(path_wide.as_ptr()),
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        };
        let handle = match open(FILE_FLAG_BACKUP_SEMANTICS) {
            Ok(h) => h,
            // 「無い」系はそのまま失敗（開き直しても同じ）。
            Err(e)
                if e.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                    || e.code() == ERROR_PATH_NOT_FOUND.to_hresult() =>
            {
                return Err(to_io_error(&e));
            }
            // reparse を解決できないファイル（AppExecLink 等）は reparse point 自体を開く。
            Err(_) => open(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .map_err(|e| to_io_error(&e))?,
        };
        // 所有権を包みに預けて、以後どの経路でも `CloseHandle` を忘れない。
        let handle = Owned::new(handle);

        let mut standard = FILE_STANDARD_INFO::default();
        GetFileInformationByHandleEx(
            *handle,
            FileStandardInfo,
            &mut standard as *mut FILE_STANDARD_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
        .map_err(|e| to_io_error(&e))?;

        let link_id = if standard.NumberOfLinks > 1 {
            let mut id = FILE_ID_INFO::default();
            let got = GetFileInformationByHandleEx(
                *handle,
                FileIdInfo,
                &mut id as *mut FILE_ID_INFO as *mut core::ffi::c_void,
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            );
            let file_id = u128::from_le_bytes(id.FileId.Identifier);
            (got.is_ok() && file_id != 0).then_some((id.VolumeSerialNumber, file_id))
        } else {
            None
        };

        Ok(crate::application::folder_size::FileAllocation {
            allocated: standard.AllocationSize.max(0) as u64,
            link_id,
        })
    }
}

/// `path` の実体の識別子（ボリュームのシリアル番号と 128 ビットの FileId）。取れない・FileId が
/// 全ゼロ（`FileIdInfo` を返さない FS の一部）なら `None`。
///
/// 属性だけの（`FILE_READ_ATTRIBUTES`）オープンで `FileIdInfo` を引く。**`FILE_FLAG_OPEN_REPARSE_POINT`
/// は付けない**——junction・ディレクトリ symlink・ファイル symlink を辿った先の**実体**の ID が
/// 欲しい（リンク自身の ID では別名どうしが一致しない）。ハードリンクは同じ値になる。
///
/// **UI スレッドから呼ばない。** ハンドルを開くので到達不能な NAS で数十秒ブロックしうる（#1198）。
pub fn file_identity(path: &Path) -> Option<crate::domain::file_system::FileIdentity> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
        GetFileInformationByHandleEx, OPEN_EXISTING,
    };
    use windows::core::Owned;

    let path_wide = win32_path::existing_item_wide(path);
    unsafe {
        let handle = CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let handle = Owned::new(handle);
        let mut id = FILE_ID_INFO::default();
        GetFileInformationByHandleEx(
            *handle,
            FileIdInfo,
            &mut id as *mut FILE_ID_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
        .ok()?;
        let file_id = u128::from_le_bytes(id.FileId.Identifier);
        (file_id != 0).then_some(crate::domain::file_system::FileIdentity {
            volume_serial: id.VolumeSerialNumber,
            file_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::VecSink;
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows::core::HRESULT;

    /// ハードリンクは同じ実体なので同じ識別子、別のファイルは別の識別子になる。
    /// 落ちる条件: ハンドルの ID を取らずパスやサイズで代用する／ボリュームか FileId の片方しか見ない。
    #[test]
    fn file_identity_matches_for_hard_links_and_differs_otherwise() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let a = temp.path().join("a.bin");
        let b = temp.path().join("b.bin");
        let other = temp.path().join("other.bin");
        std::fs::write(&a, b"same").expect("a");
        std::fs::write(&other, b"same").expect("other");
        std::fs::hard_link(&a, &b).expect("hard link");
        let ia = file_identity(&a).expect("a の識別子");
        let ib = file_identity(&b).expect("b の識別子");
        let io = file_identity(&other).expect("other の識別子");
        assert_eq!(ia, ib);
        assert_ne!(ia, io, "内容が同じでも別のファイルは別の識別子");
        assert!(file_identity(&temp.path().join("missing.bin")).is_none());
    }

    /// ディレクトリ symlink 経由でも実体の識別子は同じ。シンボリックリンクを作れない環境
    /// （開発者モードも昇格も無い）ではスキップする。
    /// 落ちる条件: `FILE_FLAG_OPEN_REPARSE_POINT` を付けてリンク自身を開く。
    #[test]
    fn file_identity_is_equal_through_a_directory_link() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let real = temp.path().join("real");
        std::fs::create_dir(&real).expect("real");
        std::fs::write(real.join("x.bin"), b"x").expect("x");
        let link = temp.path().join("link");
        if std::os::windows::fs::symlink_dir(&real, &link).is_err() {
            eprintln!("symlink を作れない環境のためスキップ");
            return;
        }
        let direct = file_identity(&real.join("x.bin")).expect("直接");
        let via = file_identity(&link.join("x.bin")).expect("リンク経由");
        assert_eq!(direct, via);
        assert_eq!(file_identity(&real), file_identity(&link));
    }

    /// 占有サイズはクラスタ単位に切り上がる。1 バイトのファイルは 1 クラスタ以内、200000 バイトは
    /// 論理サイズ以上でクラスタ（4096 の倍数。NTFS 既定。ここは dev/CI の C: 前提）。
    #[test]
    fn file_allocation_reports_cluster_rounded_size() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let small = temp.path().join("small.bin");
        let big = temp.path().join("big.bin");
        std::fs::write(&small, [1u8]).expect("write");
        std::fs::write(&big, vec![7u8; 200_000]).expect("write");

        let s = file_allocation(&small).expect("small");
        assert!(s.allocated <= 65536, "実際: {}", s.allocated);
        assert_eq!(s.link_id, None);

        let b = file_allocation(&big).expect("big");
        assert!(b.allocated >= 200_000, "実際: {}", b.allocated);
        assert_eq!(b.allocated % 4096, 0, "クラスタ単位のはず: {}", b.allocated);
        assert_eq!(b.link_id, None);
    }

    /// ハードリンクの 2 名は同じ link_id を返す（占有を 1 回だけ数える根拠）。
    #[test]
    fn file_allocation_shares_link_id_between_hardlinks() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let a = temp.path().join("a.bin");
        let b = temp.path().join("b.bin");
        std::fs::write(&a, vec![7u8; 5000]).expect("write");
        std::fs::hard_link(&a, &b).expect("hard link");

        let fa = file_allocation(&a).expect("a");
        let fb = file_allocation(&b).expect("b");
        assert!(fa.link_id.is_some(), "リンク数 2 なら Some のはず");
        assert_eq!(fa.link_id, fb.link_id);
    }

    /// 開けなかった reparse ファイル（AppExecLink 等）も開き直しで `Ok` になる。
    /// WindowsApps に reparse 属性（0x400）付きのファイルが無い環境では何も検証せず戻る。
    #[test]
    fn file_allocation_opens_unresolvable_reparse_files() {
        use std::os::windows::fs::MetadataExt;

        let Ok(local) = std::env::var("LOCALAPPDATA") else {
            eprintln!("skip: LOCALAPPDATA が無い");
            return;
        };
        let dir = Path::new(&local).join("Microsoft").join("WindowsApps");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            eprintln!("skip: WindowsApps が読めない");
            return;
        };
        let mut checked = 0;
        for entry in entries.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_file() && meta.file_attributes() & 0x400 != 0 {
                let path = entry.path();
                assert!(
                    file_allocation(&path).is_ok(),
                    "開けるはず: {}",
                    path.display()
                );
                checked += 1;
            }
        }
        if checked == 0 {
            eprintln!("skip: reparse 属性付きのファイルが WindowsApps に無い");
        }
    }

    /// 無いパスは `Err`（呼び出し側が論理サイズで代用する）。
    #[test]
    fn file_allocation_missing_path_is_an_error() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        assert!(file_allocation(&temp.path().join("none.bin")).is_err());
    }

    /// `u32` の HRESULT からエラーを組む。実際に届く値（`0x80070003`）の見た目のまま書く。
    fn error_from(hresult: u32) -> windows::core::Error {
        windows::core::Error::from_hresult(HRESULT(hresult as i32))
    }

    /// 列挙と単一取得の双方が作成日時（#1500）を載せ、値が **`FindFirstFileW` とは別 API**
    /// （`std::fs::Metadata::created` = `GetFileInformationByHandle` 系）の答えと一致すること。
    ///
    /// 「`Some` である」だけを見ると `ftLastWriteTime` を読む取り違えが緑で通るので、
    /// 独立した経路の値と突き合わせる。**更新日時を 10 年前へ書き換えて両者を離す**のが要点で、
    /// 作って書くだけでは作成日時と更新日時が同じ 100ns 値になり、取り違えても一致してしまう。
    #[test]
    fn listing_and_get_item_supply_the_creation_time_from_find_data() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let file = temp.path().join("created.txt");
        std::fs::write(&file, b"x").expect("write");

        let long_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 365 * 24 * 60 * 60);
        crate::infrastructure::local_filesystem::crud::update_timestamps(
            &file,
            None,
            Some(long_ago),
            None,
            None,
        )
        .expect("更新日時の書き換え");

        let truth = std::fs::metadata(&file)
            .expect("metadata")
            .created()
            .expect("NTFS は作成日時を持つ");

        let mut sink = VecSink::default();
        list_directory(temp.path(), &mut sink, None).expect("list");
        let listed = sink
            .items
            .iter()
            .find(|i| i.name == "created.txt")
            .expect("列挙結果に対象が居る");
        assert_eq!(
            listed.created,
            Some(truth),
            "列挙の作成日時が別 API の答えと違う"
        );
        assert_ne!(
            listed.created, listed.last_modified,
            "作成日時が更新日時の写しになっている"
        );

        let single = get_item(&file).expect("get_item");
        assert_eq!(
            single.created,
            Some(truth),
            "単一取得の作成日時が別 API の答えと違う"
        );

        // `..` は合成項目なので日時を持たない。
        let parent = sink
            .items
            .iter()
            .find(|i| i.name == "..")
            .expect("`..` が居る");
        assert_eq!(parent.created, None);
    }

    /// 「一致無し」は **HRESULT でラップされた形**で届く。
    #[test]
    fn is_no_match_accepts_hresult_wrapped_codes() {
        assert!(is_no_match(&error_from(0x80070002))); // ERROR_FILE_NOT_FOUND
        assert!(is_no_match(&error_from(0x80070003))); // ERROR_PATH_NOT_FOUND
    }

    /// **生の Win32 コードは届かない**。`2` / `3` と比べていたのが #1673 の穴で、
    /// この向きを測っておかないと元の書き方へ戻す変異が緑で通る。
    #[test]
    fn is_no_match_rejects_bare_win32_codes_and_other_failures() {
        assert!(!is_no_match(&error_from(ERROR_FILE_NOT_FOUND.0)));
        assert!(!is_no_match(&error_from(ERROR_PATH_NOT_FOUND.0)));
        assert!(!is_no_match(&error_from(0x80070005))); // ERROR_ACCESS_DENIED
        assert!(!is_no_match(&error_from(0x80004005))); // E_FAIL
    }

    /// 分類外の失敗は Win32 コードで [`std::io::Error`] を組む。HRESULT のまま渡すと
    /// 利用者には `os error -2147024891` という値が出る（#1673）。
    #[test]
    fn to_io_error_uses_the_win32_code_not_the_raw_hresult() {
        let AppError::Io(io) = to_io_error(&error_from(0x80070005)) else {
            panic!("Io を期待");
        };
        assert_eq!(io.raw_os_error(), Some(ERROR_ACCESS_DENIED.0 as i32));
    }

    /// 「一致無し」でもパスが実在するなら**空ディレクトリ**として正常終了し、蓄積済みの
    /// `..` を渡す。実在するのに `ERROR_FILE_NOT_FOUND` が返る経路（空のドライブルート）は
    /// 単体テストからは作れないので、失敗の分類だけをここで固定する。
    #[test]
    fn a_no_match_failure_on_an_existing_path_finishes_as_an_empty_directory() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut sink = VecSink::default();
        let batch = vec![FileItem::new(
            "..".to_string(),
            temp.path().to_path_buf(),
            FileType::ParentDir,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        )];

        let res = finish_failed_listing(&error_from(0x80070003), temp.path(), batch, &mut sink);

        assert!(res.is_ok(), "空ディレクトリは失敗にしない: {res:?}");
        assert_eq!(sink.items.len(), 1, "蓄積済みの `..` は渡される");
    }

    /// 同じコードでもパスが実在しなければ [`AppError::PathNotFound`]。
    #[test]
    fn a_no_match_failure_on_a_missing_path_is_path_not_found() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let missing = temp.path().join("no_such_dir_lkjasdf_123456789");
        let mut sink = VecSink::default();

        let res = finish_failed_listing(&error_from(0x80070003), &missing, Vec::new(), &mut sink);

        assert!(
            matches!(res, Err(AppError::PathNotFound(_))),
            "expected PathNotFound, got {res:?}"
        );
        assert!(sink.items.is_empty(), "失敗した列挙は何も渡さない");
    }

    /// 分類に当たらない失敗は、パスが実在しなくても [`AppError::Io`] のまま。
    /// アクセス拒否を「無い」と読むと、上位が表示中のフォルダーから離れてよいと判断する。
    #[test]
    fn other_failures_stay_io_even_when_the_path_is_missing() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let missing = temp.path().join("no_such_dir_lkjasdf_123456789");
        let mut sink = VecSink::default();

        let res = finish_failed_listing(&error_from(0x80070005), &missing, Vec::new(), &mut sink);

        assert!(matches!(res, Err(AppError::Io(_))), "got {res:?}");
    }

    /// 「一致無し」の直後に存在確認が判定不能（`Err`）になったら、空ディレクトリとして
    /// **完了させない**（#2140）。`Ok(false)` 以外を空ディレクトリに一括りにする変異で落ちる
    /// （瞬断が「`..` だけの空フォルダーが正常に開いた」という無音の結果になる）。
    #[test]
    fn a_no_match_failure_with_unknown_presence_is_not_an_empty_listing() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut sink = VecSink::default();
        let batch = vec![FileItem::new(
            "..".to_string(),
            temp.path().to_path_buf(),
            FileType::ParentDir,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        )];
        let unknown = Err(AppError::Io(std::io::Error::from_raw_os_error(59)));

        let res = finish_no_match_listing(
            &error_from(0x80070003),
            temp.path(),
            unknown,
            batch,
            &mut sink,
        );

        assert!(
            matches!(res, Err(AppError::Io(_))),
            "判定不能は列挙側のエラーのまま返す（PathNotFound でも Ok でもない）: {res:?}"
        );
        assert!(sink.items.is_empty(), "失敗した列挙は `..` も渡さない");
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

    /// 末尾ピリオド / スペースを含むパスは**その名前の項目**について答えること（#1719）。
    ///
    /// # PR#1204 のときとは答えが変わっている
    ///
    /// 元はここが「置き換え前の `Path::exists()`（＝通常名前空間）と同じ答えになること」を
    /// 固定していた。通常名前空間は `foo.\bar` を `foo\bar` に解決するので、`foo` しか無くても
    /// `Present` を返すのが正しい、という契約だった。
    ///
    /// #1706 / #1719 でその前提が消えた。一覧も照会も「その名前の項目」を指すようになったため、
    /// `foo.\bar` は**開けない**（`PathNotFound`）。ここだけ通常名前空間に合わせると
    /// **開けないフォルダーを「健在」と答える**ことになり、しかも隣が消えた / 増えたときに
    /// 表示中フォルダーの生死を隣で判定してしまう。よって基準は [`exists`] 側へ揃える。
    ///
    /// #1198 が守っているのは `.` / `..` を含むパス（`path_presence_handles_dot_segments_in_real_paths`）
    /// で、そちらは今も通常名前空間の解決を保つ。
    #[test]
    fn path_presence_answers_about_the_named_item_for_trailing_dot_and_space() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("foo").join("bar")).expect("create_dir_all");

        // `foo.` という名前の項目は無い（在るのは `foo`）ので Missing。
        let via_dot = tmp.path().join("foo.").join("bar");
        assert_eq!(path_presence(&via_dot), PathPresence::Missing);
        assert_eq!(
            path_presence(&tmp.path().join("foo").join("bar.")),
            PathPresence::Missing
        );
        assert_eq!(
            path_presence(&tmp.path().join("foo").join("bar ")),
            PathPresence::Missing
        );

        // 実在する異常名なら Present（「常に Missing」で通る実装になっていないこと）。
        let real_dot = tmp.path().join("dotdir.");
        std::fs::create_dir(win32_path::exact_path(&real_dot)).expect("create dotdir.");
        assert_eq!(path_presence(&real_dot), PathPresence::Present);

        // 判定基準は一覧・照会側（`exists`）と一致していること。ここが割れると、
        // 「開けるのに消えたと言われる」か「開けないのに健在と言われる」のどちらかになる。
        for p in [
            via_dot,
            tmp.path().join("foo").join("bar."),
            tmp.path().join("foo").join("bar "),
            // 中間セグメントの末尾スペースは通常名前空間でも解決されない（＝どちらも「無い」）。
            tmp.path().join("foo ").join("bar"),
            real_dot,
            tmp.path().join("foo").join("bar"),
        ] {
            assert_eq!(
                path_presence(&p) != PathPresence::Missing,
                exists(&p),
                "{p:?} は exists() と同じ答えになるべき"
            );
        }
    }

    /// [`exists_from_probe`] が「確実に無い」（`Missing`）だけを `Ok(false)` に畳むこと（#2140）。
    ///
    /// **Unknown を `Ok(false)` に畳む変異**（Issue の欠陥そのもの——NAS の瞬断が
    /// 「パスが見つかりません」に化ける）と、**Missing を `Err` にする変異**（通常の不在確認まで
    /// エラー扱いになる）の両方でこのテストが落ちる。
    #[test]
    fn try_exists_folds_only_confirmed_absence_to_false() {
        use windows::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_FILE_NOT_FOUND,
            ERROR_INVALID_DRIVE, ERROR_INVALID_NAME, ERROR_NETNAME_DELETED, ERROR_PATH_NOT_FOUND,
            ERROR_SEM_TIMEOUT,
        };

        for code in [
            ERROR_FILE_NOT_FOUND.0,
            ERROR_PATH_NOT_FOUND.0,
            ERROR_INVALID_NAME.0,
            ERROR_INVALID_DRIVE.0,
        ] {
            assert!(
                matches!(exists_from_probe(Err(code)), Ok(false)),
                "確実な不在 {code} は Ok(false): {:?}",
                exists_from_probe(Err(code))
            );
        }

        for code in [
            ERROR_BAD_NETPATH.0,
            ERROR_NETNAME_DELETED.0,
            ERROR_BAD_NET_NAME.0,
            ERROR_SEM_TIMEOUT.0,
            ERROR_ACCESS_DENIED.0,
        ] {
            match exists_from_probe(Err(code)) {
                Err(AppError::Io(e)) => {
                    assert_eq!(e.raw_os_error(), Some(code as i32), "code={code}");
                }
                other => panic!("code={code} は Err(AppError::Io) を期待: {other:?}"),
            }
        }

        assert!(matches!(
            exists_from_probe(Ok(FILE_ATTRIBUTE_DIRECTORY.0)),
            Ok(true)
        ));
    }

    /// 到達不能な UNC 共有への `GetFileAttributesW` が実機でどう分類されるかのライブ検証
    /// （#2140）。CI 非対象・実機検証用:
    /// `cargo test --lib try_exists_unreachable_share_probe -- --ignored --nocapture`。
    ///
    /// SMB クライアントの状態（DNS 解決の失敗か、名前解決後の接続失敗か等）によって
    /// 53 / 67 / 1231 のどれかになるので値は固定しない。**`Err(AppError::Io)` であること**
    /// （＝ `Ok(false)` へ畳まれていないこと）だけを固定する。
    #[test]
    #[ignore]
    fn try_exists_unreachable_share_probe() {
        let path = Path::new(r"\\127.0.0.1\nosuchshare\x.txt");

        let result = try_exists(path);
        println!(
            "try_exists({path:?}) = {result:?}, raw_os_error = {:?}",
            match &result {
                Err(AppError::Io(e)) => e.raw_os_error(),
                _ => None,
            }
        );
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "到達不能な共有は判定不能 Err のはず: {result:?}"
        );

        assert!(!exists(path), "exists() は Err を false へ畳む");
        assert_eq!(
            path_presence(path),
            PathPresence::Unknown,
            "path_presence も在る側（Unknown）に倒すはず"
        );
    }
}
