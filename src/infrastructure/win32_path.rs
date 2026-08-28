//! Win32 へパスを渡すときの UTF-16 変換（#1198 / #1327）。
//!
//! # ここが唯一の作り方
//!
//! ローカルのパスを Win32 のファイル API へ渡すときは、このモジュールの入口だけを使う。
//! `to_wide(path.as_os_str())` を直接渡すと、その呼び出しは `MAX_PATH`(260) を超えたパスで
//! 黙って失敗する。**変換を 2 通り持つと、片方だけ直しても検査が緑になる**ため入口を
//! 集約してある。
//!
//! | 入口 | 何を指すか | 使う場所 |
//! | --- | --- | --- |
//! | [`file_api_wide`] | 通常名前空間の解決を保つ | 既定。利用者が打った文字列をそのまま解決する経路 |
//! | [`existing_item_wide`] / [`existing_dir_enum_pattern`] / [`existing_item_path`] | アプリが手にしている**その項目** | 一覧・照会・監視・容量（#1719）・属性 / 日時 / 署名検証（#1727）。異常名なら自動で `exact_wide` へ倒す |
//! | [`exact_wide`] / [`exact_path`] | 名前そのもの（必ず verbatim 化） | 異常名の項目に対する操作（#1706） |
//!
//! 変換ではなく**照会**を行う入口が 1 つだけある——[`short_path`]（8.3 短縮名、#1413）。
//! 実体に触るので、上の 3 入口と違い呼び出しにコストがある。
//!
//! # API 系統で扱いが正反対（#1327 の実測）
//!
//! 300 文字の実在ディレクトリに対し、`longPathAware` マニフェストの有無を変えた 2 本の
//! プローブで測った結果:
//!
//! | API | manifest 無し・通常形式 | manifest 無し・`\\?\` | manifest 有り・通常形式 |
//! | --- | --- | --- | --- |
//! | `GetFileAttributesW` | ERR(3) | **OK** | OK |
//! | `FindFirstFileW` | ERR(3) | **OK** | OK |
//! | `CreateFileW` | ERR(3) | **OK** | OK |
//! | `GetLongPathNameW` | ERR(3) | OK（`\\?\` 付きで返る） | OK |
//! | `SHCreateItemFromParsingName` | OK | **ERR(0x80070057)** | OK |
//!
//! つまり:
//!
//! - **ファイル API（kernel32）**: `\\?\` を付ければマニフェストもレジストリも要らずに通る。
//!   ここが [`file_api_wide`] の担当。
//! - **シェル API**（`SHCreateItemFromParsingName` / `SHParseDisplayName` / `ShellExecuteW`）:
//!   `\\?\` は **長さに関係なく `E_INVALIDARG`**。短いパスでも壊れるので**絶対に渡さない**。
//!   通常形式なら長パスでも解決できる。この境界は `shell_api_rejects_verbatim_paths` で実測ごと
//!   固定してある。
//!
//! # マニフェストが効かない機械で壊れるのは「作成」だけ（#1705 の実測）
//!
//! `longPathAware` 宣言と上記レジストリの**論理積**が偽のとき（レジストリの既定は 0）、
//! 上表の「manifest 無し・通常形式」の列がそのまま起きる。ただしシェル側で実際に壊れるのは
//! `IFileOperation::NewItem`（フォルダーの新規作成）**だけ**で、リネーム・削除・コピー / 移動・
//! プロパティ・アイコン・サムネイル・同期状態はいずれも 260 超で通った。
//!
//! **8.3 短縮名への退避で説明してはいけない。** 短い名前を深く重ねて 8.3 短縮形が 314 文字に
//! なる（＝退避しても 260 を超える）木でも通り、`SIGDN_FILESYSPATH` は長形のまま返った。
//! これは実測であって契約ではないので、「長パス対応済み」とは書かない。詳細と、非シェル経路へ
//! 落とさないと決めた理由は `docs/dev/specs/filesystem/path_handling.md` §4.8。
//!
//! # verbatim を外へ漏らさない
//!
//! 変換した形は Win32 の呼び出し口の中で閉じる。`GetLongPathNameW` のように**パスを返す**
//! API は `\\?\` 付きのまま返してくるので、[`strip_verbatim_prefix`] で戻す。漏らすと
//! アプリの持つパスの形が経路ごとに変わり、パス同士の突き合わせ（`transfer::match_key` と
//! シェル捕捉側の `SIGDN_FILESYSPATH`）が一致しなくなる。
//!
//! # シェルで指せない名前がある（#1706）
//!
//! [`file_api_wide`] は「通常名前空間の解決に依存するパスは変換しない」と決めている
//! ——これは**通常のパスを扱うための既定**で、異常名そのものを指したい呼び出しには合わない。
//! 名前そのものを指す入口は [`exact_wide`] / [`exact_path`] のほうで、使ってよいのは
//! [`is_shell_addressable`] が偽の項目に対する操作だけ。既定は変えない（#1198 の回帰防止）。
//!
//! # 「その項目」を指したい呼び出しは既定では足りない（#1719）
//!
//! 一覧・照会・監視のように**実在する項目を既に手にしている**呼び出しでは、既定の変換は
//! 失敗するだけでなく**隣の項目を指す**（`C:\dir\dotdir.\*` の列挙は隣の `dotdir` の中身を
//! 返す。実測）。これらは [`existing_item_wide`] を通す——選び分けを 1 か所に置いてあり、
//! 呼び出し側は「その項目を指したい」とだけ言えばよい。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// パス区切り `\` の UTF-16 コードユニット。
const BACKSLASH: u16 = b'\\' as u16;
const SLASH: u16 = b'/' as u16;
/// `\\?\`
const VERBATIM: [u16; 4] = [BACKSLASH, BACKSLASH, b'?' as u16, BACKSLASH];
/// `UNC\`
const UNC: [u16; 4] = [b'U' as u16, b'N' as u16, b'C' as u16, BACKSLASH];

/// verbatim 化すると**意味が変わる**パスか（#1198・PR#1204 レビュー指摘）。
///
/// `\\?\` を付けると OS はパスを一切正規化しなくなる。通常名前空間が黙って行っている解決に
/// 依存したパスをそのまま verbatim 化すると、**別のものを照会して健在なフォルダーを消えたことに
/// してしまう**。実機で確かめた差は次のとおり（`foo\bar` だけが実在する状態での
/// `GetFileAttributesW`）:
///
/// | パス | 通常 | verbatim | `Path::exists()` |
/// | --- | --- | --- | --- |
/// | `foo.\bar`（中間の末尾ピリオド） | OK | err=3 | true |
/// | `foo \bar`（中間の末尾スペース） | err=3 | err=3 | false |
/// | `foo\bar.`（末尾ピリオド） | OK | err=2 | true |
/// | `foo\bar `（末尾スペース） | OK | err=2 | true |
/// | `foo\.\bar` | OK | err=3 | true |
///
/// 通常名前空間の結果を維持するため、**セグメントが `.` / `..` そのもの**か、**末尾がピリオド
/// またはスペース**なら変換しない。変換しなくても短いパスは通常どおり照会できる（失うのは
/// `MAX_PATH` 超での長パス対応だけで、この種の名前と長パスが同時に来ることは実質無い）。
///
/// この「変換しない」判断は**異常名（末尾ピリオド / スペース）の救済とは正面から衝突する**。
/// 救済するなら通常名前空間の解決を捨てる決定が要るので、別の Issue で扱う。
///
/// 判定に [`std::path::Path::components`] は**使えない**。途中の `.` は正規化されて列挙されない
/// ため（`C:\foo\.\bar` は `foo`, `bar` の 2 つになる）ガードを素通りする。生の UTF-16 コード単位を
/// 見るので、サロゲートを壊すこともない（区切りも `.` もスペースも ASCII なので、サロゲートの
/// 下位単位と取り違える余地が無い）。
fn relies_on_win32_normalization(units: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    const SPACE: u16 = b' ' as u16;
    units.split(|&u| u == BACKSLASH || u == SLASH).any(|seg| {
        seg == [DOT] || seg == [DOT, DOT] || matches!(seg.last(), Some(&DOT) | Some(&SPACE))
    })
}

/// 拡張子を持たない**裸の**予約デバイス名（#1706）。
///
/// `CON.txt` のように拡張子が付くと通常のファイルとして扱われる——kernel32 もシェルも
/// `IFileOperation` も通る（実測）。弾く必要があるのは裸の形だけ。作成時の入力検証
/// （`local_filesystem::validation::validate_new_file_name`）が語幹まで見て広く弾くのは別の
/// 話で、あちらは「利用者が打ち間違えた」を止めるためのもの。
const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// この名前をシェル API で指せるか（#1706）。
///
/// 指せない名前に対しては `SHCreateItemFromParsingName` / `ILCreateFromPathW` /
/// `SHCreateItemFromRelativeName` のいずれも失敗し、`IFileOperation` へ渡す `IShellItem` を
/// 作れない。Windows 11 26200 / ローカル NTFS での実測（2026-08-16）:
///
/// | 名前 | 一覧 | kernel32 通常形式 | kernel32 `\\?\` | シェル解析名 |
/// | --- | --- | --- | --- | --- |
/// | `foo.` / `foo ` | 実表記で返る | `ERROR_FILE_NOT_FOUND` | OK | `0x80070002` |
/// | `CON` / `AUX` / `COM1`（裸） | 実表記で返る | OK（実体を指す） | OK | `0x800704B0` |
/// | `CON.txt` / `PRN.txt` | 実表記で返る | OK | OK | **OK** |
///
/// **末尾ピリオド / スペースでは通常形式が別のものを指しうる**のが厄介なところで、
/// `CON.` の通常形式は末尾を落として実在する `CON` に解決される。だからこの述語が真の
/// 項目に対しては [`exact_wide`] / [`exact_path`] を使う（通常形式で操作すると、
/// **利用者が選んでいない別の項目**を消したりリネームしたりする）。
///
/// 判定は生の UTF-16 コード単位で行う。`to_string_lossy()` を挟むと未対サロゲートを含む名前が
/// U+FFFD へ置換されて別の名前になる（#1563）。区切りも `.` もスペースも予約名も ASCII なので、
/// サロゲートの下位単位と取り違える余地は無い。
pub fn is_shell_addressable(name: &OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let units: Vec<u16> = name.encode_wide().collect();
    !is_shell_unaddressable_units(&units)
}

/// パスのいずれかのセグメントがシェルで指せない名前か（#1706）。
///
/// 祖先が異常名なら、その配下の項目もシェルでは指せない（`C:\dot.\child.txt` の解析名は
/// 祖先の解決で失敗する）。だから葉だけでなく全セグメントを見る。
pub fn has_shell_unaddressable_component(path: &Path) -> bool {
    first_shell_unaddressable_component(path).is_some()
}

/// パスの中で**最初に**シェルで指せない名前になっているセグメントを返す（#1720）。
///
/// [`has_shell_unaddressable_component`] の実体。エラー文言に「どの名前を直せばよいか」を
/// 載せるために必要で、述語と別々に走査すると判定と表示がずれる（表示だけ別の規則になる）。
pub fn first_shell_unaddressable_component(path: &Path) -> Option<OsString> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    units
        .split(|&u| u == BACKSLASH || u == SLASH)
        .find(|seg| is_shell_unaddressable_units(seg))
        .map(OsString::from_wide)
}

fn is_shell_unaddressable_units(seg: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    const SPACE: u16 = b' ' as u16;
    if seg.is_empty() {
        return false;
    }
    // `.` / `..` はパスの構文であって名前ではない。ここで真にすると、相対指定を含むパスが
    // まるごと「異常名」に化けて exact 経路へ落ちる。
    if seg == [DOT] || seg == [DOT, DOT] {
        return false;
    }
    if matches!(seg.last(), Some(&DOT) | Some(&SPACE)) {
        return true;
    }
    // 予約デバイス名は ASCII なので、コード単位をそのまま ASCII として比べられる。
    RESERVED_DEVICE_NAMES.iter().any(|reserved| {
        reserved.len() == seg.len()
            && reserved
                .as_bytes()
                .iter()
                .zip(seg)
                .all(|(&r, &u)| u16::from(r.to_ascii_lowercase()) == to_ascii_lower(u))
    })
}

fn to_ascii_lower(u: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&u) {
        u + 32
    } else {
        u
    }
}

/// パスを Win32 の**ファイル API** へ渡す UTF-16（NUL 終端）へ変換する。可能なら
/// **extended-length 形式**（`\\?\C:\…` / `\\?\UNC\server\share\…`）にする。
///
/// シェル API へは渡さないこと（モジュール冒頭を参照。`\\?\` は短いパスでも `E_INVALIDARG`）。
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
/// # 組み立ては UTF-16 コード単位のまま行う
///
/// 途中で `to_string_lossy()` を挟むと、Windows で有効な**未対のサロゲート**を含むフォルダー名が
/// U+FFFD へ置換され、**存在しない別のパス**を Win32 へ渡すことになる（#1563）。接頭辞の付加も
/// `/`→`\` の置換も ASCII のコード単位だけを触るので、サロゲートに触れずに済む。
pub fn file_api_wide(path: &Path) -> Vec<u16> {
    convert(path, Resolution::ViaNormalNamespace)
}

/// パスを「**名前そのもの**」として Win32 のファイル API へ渡す UTF-16（NUL 終端）へ変換する。
///
/// [`file_api_wide`] との違いは、通常名前空間の正規化に依存するパス（末尾ピリオド / スペース）も
/// **必ず** verbatim 化すること。`C:\dir\foo.` は正規化後の `C:\dir\foo` ではなく `foo.` という
/// 名前の項目そのものを指す。
///
/// 使ってよいのは [`is_shell_addressable`] が偽の項目に対する操作だけ（#1706）。通常のパスに
/// 使うと `C:\foo.\bar` のような「通常名前空間なら解決できるパス」を取り逃がし、#1198 の
/// 「表示中フォルダーが消えた」回帰を再現する。
///
/// `.` / `..` は verbatim では解決されないので、**呼び出し前に正規化しておく**こと
/// （`domain::virtual_path::normalize_path_buf`）。この関数は正規化しない。
pub fn exact_wide(path: &Path) -> Vec<u16> {
    convert(path, Resolution::ExactName)
}

/// アプリが持っている「**その項目**」を指す形へ変換する（#1719）。
///
/// [`file_api_wide`]（既定）と [`exact_wide`]（名前そのもの）の**選び分けをここ 1 か所に置く**。
/// 一覧・ツリー・設定の復元パスのように「実在する項目を既に手にしていて、それを照会・監視・
/// 列挙したい」呼び出しはこれを通す。異常名なら `exact_wide`、それ以外は `file_api_wide`。
///
/// # なぜ既定のままではいけないか（実測。Windows 11 26200 / ローカル NTFS, 2026-08-16）
///
/// 通常名前空間は**セグメント末尾のピリオドを、途中のセグメントでも落とす**。つまり
/// `C:\dir\dotdir.\*` の列挙は `C:\dir\dotdir\*` になる——隣に普通の `dotdir` が在れば
/// **エラーにならず隣の中身が返る**。`FindFirstFileW` も `GetFileAttributesW` も成功するので、
/// アプリからは正しく開けたようにしか見えない。
///
/// | 実在するもの | 既定の変換で `dotdir.` を一覧 | この入口で一覧 |
/// | --- | --- | --- |
/// | `dotdir.` だけ | `ERROR_PATH_NOT_FOUND` | 自分の子 |
/// | `dotdir.` と `dotdir` | **`dotdir` の子**（無言） | 自分の子 |
///
/// **末尾スペースは途中のセグメントでは落ちない**（`C:\dir\spacedir \child.txt` は通常形式でも
/// 実体に届く）ので、症状が出るのは末尾ピリオドと、パス末尾のセグメント（照会・監視・容量）
/// だけ。ただし判定を 2 通りに割らない——[`has_shell_unaddressable_component`] が
/// 真なら `exact_wide` へ倒す。exact 形はどちらの名前でも常に正しい実体を指す（実測）。
///
/// # 既定（[`file_api_wide`]）はそのまま残す
///
/// `C:\foo.\bar` と打たれたとき通常名前空間なら `C:\foo\bar` に解決される、という #1198 の
/// 保護は既定側に残る。この入口を使うのは「その名前の項目を手にしている」呼び出しだけで、
/// 利用者が打った文字列をそのまま解決する経路（`.` / `..` を含むパス）では使わない
/// （`.` / `..` は [`has_shell_unaddressable_component`] が偽を返すのでここでも変換されない）。
///
/// ただし**異常名と `.` / `..` が同じパスに混ざると exact 側へ倒れ、そこでは `.` / `..` が
/// 解決されない**（`C:\dotdir.\..\other`）。[`exact_wide`] と同じく、呼び出し前に
/// `domain::virtual_path::normalize_path_buf` を通しておくこと（`list_directory` はそうしている）。
/// この関数は正規化しない。
pub fn existing_item_wide(path: &Path) -> Vec<u16> {
    if has_shell_unaddressable_component(path) {
        exact_wide(path)
    } else {
        file_api_wide(path)
    }
}

/// [`exact_wide`] と同じ変換を `PathBuf` で返す（`std::fs` へ渡す用）。
///
/// `std::fs` は自前で `\\?\` を付けるが、その変換は通常名前空間の正規化を前提にした形なので、
/// 末尾ピリオド / スペースの名前には届かない。**先に verbatim 形へ変換して渡す**と、std は
/// 既に verbatim なパスをそのまま使う。再帰削除（`remove_dir_all`）のようにパスを自分で
/// 組み立てて降りていく API でも、接頭辞は子へ引き継がれる。
pub fn exact_path(path: &Path) -> PathBuf {
    path_from_wide(exact_wide(path))
}

/// アプリが持っている「**その項目**」を指す形を `PathBuf` で返す（`std::fs` へ渡す用。#1727）。
///
/// [`existing_item_wide`] の `std::fs` 版で、選び分けは同じ 1 か所（この関数は
/// [`has_shell_unaddressable_component`] を自分で判定しない）。`std::fs` は自前で `\\?\` を
/// 付けるが、その変換は通常名前空間の正規化を前提にした形なので、末尾ピリオド / スペースの
/// 名前には届かず**隣の項目の情報を返す**（`symlink_metadata(r"C:\dir\dot.")` は `dot` を読む）。
///
/// [`exact_path`] と同じく `.` / `..` は解決されないので、呼び出し前に
/// `domain::virtual_path::normalize_path_buf` を通しておくこと。
pub fn existing_item_path(path: &Path) -> PathBuf {
    path_from_wide(existing_item_wide(path))
}

/// NUL 終端の UTF-16 を `PathBuf` へ戻す（`std::fs` へ渡す形）。
///
/// 終端を外す手順を [`exact_path`] と [`existing_item_path`] で 2 度書かない——片方だけ
/// 外し忘れると、名前の末尾に NUL の付いた**存在しないパス**を `std::fs` へ渡すことになる。
fn path_from_wide(mut units: Vec<u16>) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    units.pop(); // NUL 終端を外す
    PathBuf::from(OsString::from_wide(&units))
}

/// パスの解決をどちらに寄せるか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Resolution {
    /// 通常名前空間の解決を保つ（既定。`C:\foo.\bar` は `C:\foo\bar` を指したまま）。
    ViaNormalNamespace,
    /// 名前そのものを指す（異常名の救済。#1706）。
    ExactName,
}

fn convert(path: &Path, resolution: Resolution) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};

    fn terminated(mut units: Vec<u16>) -> Vec<u16> {
        units.push(0);
        units
    }

    let units: Vec<u16> = path.as_os_str().encode_wide().collect();

    if !path.is_absolute() {
        return terminated(units);
    }
    // 通常名前空間の正規化に依存するパスは verbatim 化すると別のものを指す。
    if resolution == Resolution::ViaNormalNamespace && relies_on_win32_normalization(&units) {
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

/// **実在するディレクトリ**の列挙パターン `<dir>\*`（NUL 終端）を組む。
///
/// [`existing_item_wide`] を通すので、長パスでも（#1327）異常名でも（#1719）`FindFirstFileW`
/// が実体に届く。パターンを別途 `encode_wide()` から組み直すと、そこだけ変換が抜けて
/// **長いフォルダーの一覧だけが空になる**／**異常名のフォルダーで隣の中身が出る**。
pub fn existing_dir_enum_pattern(dir: &Path) -> Vec<u16> {
    let mut units = existing_item_wide(dir);
    // 末尾の NUL を外してから区切りとワイルドカードを足す。
    units.pop();
    if units.last() != Some(&BACKSLASH) {
        units.push(BACKSLASH);
    }
    units.push(u16::from(b'*'));
    units.push(0);
    units
}

/// 8.3 短縮名（`C:\PROGRA~1\a.txt`）を引く（#1413）。取得できなければ `None`。
///
/// **このモジュールで唯一「実体に触る」入口**。`GetShortPathNameW` は
/// [パスが実在しないと失敗する](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getshortpathnamew)
/// （実測 2026-08-28: `C:\no\such\path` で `ERROR_PATH_NOT_FOUND`）ので、可否を先に問い合わせる
/// 経路はファイル I/O を伴う。到達不能な共有では数十秒ブロックしうる（#881）ため、
/// **メニューの有効条件には使わず**、利用者が明示的に実行したときにだけ呼ぶ。
///
/// 8.3 生成が無効なボリュームでは**失敗せず、短縮の要らない部分をそのまま返す**（実測:
/// `C:\Windows\System32\drivers\etc\hosts` は入力と同一）。つまり戻り値が入力と等しいことは
/// エラーではない。
///
/// 変換は [`existing_item_wide`]（アプリが手にしている「その項目」）を通すので長パス・異常名でも
/// 届くが、その結果 `\\?\` 付きで返る（実測: `\\?\C:\Program Files` → `\\?\C:\PROGRA~1`）。
/// **アプリの持つ形へ戻すため [`strip_verbatim_prefix`] を必ず通す**——ここを省くと、利用者が
/// 8.3 を頼んだのに `\\?\` の付いた別形式が貼られる。
pub fn short_path(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::core::PCWSTR;

    let wide = existing_item_wide(path);
    let src = PCWSTR(wide.as_ptr());
    // 1 回目は必要な長さ（NUL 込み）を訊く。0 は失敗。
    let needed = unsafe { GetShortPathNameW(src, None) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    let written = unsafe { GetShortPathNameW(src, Some(&mut buf)) };
    // 2 回目の戻り値は NUL を含まない長さ。0 と「バッファに収まらなかった」は失敗として扱う。
    if written == 0 || written as usize >= buf.len() {
        return None;
    }
    let stripped = strip_verbatim_prefix(&buf[..written as usize]);
    Some(PathBuf::from(OsString::from_wide(&stripped)))
}

/// Win32 が返したパスから `\\?\` を剥がしてアプリが持つ形へ戻す。
///
/// `GetLongPathNameW` に verbatim を渡すと **verbatim のまま**返ってくる（実測: 300 文字の
/// ディレクトリで戻り値 304 文字）。そのまま使うとアプリの持つパスの形が経路ごとに変わる。
///
/// `\\?\UNC\server\share` は `\\server\share` へ戻す（`UNC\` を落として区切りを 2 つに戻す）。
/// verbatim でないものはそのまま返す。
pub fn strip_verbatim_prefix(units: &[u16]) -> Vec<u16> {
    if !units.starts_with(&VERBATIM) {
        return units.to_vec();
    }
    let rest = &units[VERBATIM.len()..];
    if rest.starts_with(&UNC) {
        // `UNC\server\…` の `UNC` だけを落とす。残りは `\server\…` なので `\` を 1 つ足すと
        // `\\server\…` になる。
        let mut out = vec![BACKSLASH];
        out.extend_from_slice(&rest[UNC.len() - 1..]);
        return out;
    }
    rest.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NUL 終端を外して文字列で見る。
    fn text(p: &str) -> String {
        let w = file_api_wide(Path::new(p));
        assert_eq!(w.last(), Some(&0), "NUL 終端されていること");
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    #[test]
    fn file_api_wide_converts_only_what_it_may() {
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

    /// `MAX_PATH` 超のパスは**必ず** verbatim 化される。
    ///
    /// この検査だけは実ファイルシステムにも `longPathAware` にも依存しない。開発機は
    /// `LongPathsEnabled=1` なので、マニフェスト宣言を入れた後は FS を触る検査が
    /// **変換が無くても緑になる**（#1327）。環境に肩代わりさせない門番をここに置く。
    #[test]
    fn paths_longer_than_max_path_are_always_converted() {
        let long = format!(r"C:\{}", "s".repeat(300));
        assert!(long.len() > 260, "前提: MAX_PATH 超");
        assert!(
            text(&long).starts_with(r"\\?\C:\"),
            "MAX_PATH 超は verbatim 化する"
        );

        let unc = format!(r"\\server\share\{}", "s".repeat(300));
        assert!(text(&unc).starts_with(r"\\?\UNC\server\share\"));
    }

    /// 妥当な UTF-16 でないフォルダー名（未対のサロゲート）を欠落させないこと（#1563）。
    ///
    /// 組み立ての途中で `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、**存在しない
    /// 別のパス**を Win32 へ渡す＝健在なフォルダーが消えたことになる。
    #[test]
    fn file_api_wide_keeps_lone_surrogates() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>\sub`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x005C, 0x0073, 0x0075, 0x0062,
        ];
        let dir = OsString::from_wide(&raw);
        let got = file_api_wide(Path::new(&dir));

        let mut expected: Vec<u16> = r"\\?\".encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.push(0);
        assert_eq!(got, expected);
        assert!(!got.contains(&0xFFFD), "置換文字が混ざってはいけない");
    }

    /// NUL 終端を外して文字列で見る（`existing_item_wide` 版）。
    fn existing(p: &str) -> String {
        let w = existing_item_wide(Path::new(p));
        assert_eq!(w.last(), Some(&0), "NUL 終端されていること");
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    fn pattern(p: &str) -> String {
        let w = existing_dir_enum_pattern(Path::new(p));
        assert_eq!(w.last(), Some(&0), "NUL 終端されていること");
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    #[test]
    fn enum_pattern_appends_the_wildcard_to_the_converted_path() {
        assert_eq!(pattern(r"C:\foo"), r"\\?\C:\foo\*");
        // 既に区切りで終わっているなら足さない（`C:\` のルート）。
        assert_eq!(pattern(r"C:\"), r"\\?\C:\*");
        assert_eq!(pattern(r"\\server\share"), r"\\?\UNC\server\share\*");
        // 変換されないパスにもワイルドカードは付く（変換の有無と独立）。
        assert_eq!(pattern(r"C:\foo\.\bar"), r"C:\foo\.\bar\*");
        // 長パスは変換されたうえでパターンになる。
        let long = format!(r"C:\{}", "s".repeat(300));
        assert!(pattern(&long).starts_with(r"\\?\C:\"));
        assert!(pattern(&long).ends_with(r"\*"));
    }

    /// 「その項目を指す」入口は異常名を必ず verbatim 化する（#1719）。
    ///
    /// **既定（[`file_api_wide`]）と対で見る。** 既定が一緒に変換し始めたら #1198 の回帰
    /// （利用者が打った `C:\foo.\bar` が `C:\foo\bar` に解決されなくなる）なので、同じ入力を
    /// 並べて両方を固定する。
    #[test]
    fn existing_item_wide_converts_abnormal_names_only() {
        // 末尾ピリオド / スペース: 既定は据え置き、この入口は verbatim 化。
        assert_eq!(text(r"C:\foo\bar."), r"C:\foo\bar.");
        assert_eq!(existing(r"C:\foo\bar."), r"\\?\C:\foo\bar.");
        assert_eq!(text("C:\\foo\\bar "), "C:\\foo\\bar ");
        assert_eq!(existing("C:\\foo\\bar "), "\\\\?\\C:\\foo\\bar ");
        // 祖先が異常名でも同じ（配下の項目もその祖先を通らないと届かない）。
        assert_eq!(text(r"C:\foo.\bar"), r"C:\foo.\bar");
        assert_eq!(existing(r"C:\foo.\bar"), r"\\?\C:\foo.\bar");
        assert_eq!(
            existing(r"\\server\share\foo.\bar"),
            r"\\?\UNC\server\share\foo.\bar"
        );

        // 普通のパスは既定と 1 ビットも違わない。
        for p in [
            r"C:\foo\bar",
            r"\\server\share\foo",
            r"C:\a.b\..c\d..e",
            r"C:\foo\CON.txt",
            r"docs\readme.txt",
        ] {
            assert_eq!(existing(p), text(p), "{p} は既定と同じ形で渡る");
        }

        // `.` / `..` はパスの構文。ここを変換すると通常名前空間の解決が消える（#1198）。
        assert_eq!(existing(r"C:\foo\.\bar"), r"C:\foo\.\bar");
        assert_eq!(existing(r"C:\foo\..\bar"), r"C:\foo\..\bar");
        assert_eq!(existing(r"C:\foo\bar\.."), r"C:\foo\bar\..");
    }

    /// 列挙パターンも「その項目」を指すこと（#1719）。
    ///
    /// ここが既定の変換に戻ると、`C:\dir\dotdir.\*` は隣の `C:\dir\dotdir\*` を列挙する
    /// ——**エラーにならず別のフォルダーの中身が出る**（実測）。
    #[test]
    fn enum_pattern_points_at_the_abnormal_directory_itself() {
        assert_eq!(pattern(r"C:\dir\dotdir."), r"\\?\C:\dir\dotdir.\*");
        assert_eq!(
            pattern("C:\\dir\\spacedir "),
            "\\\\?\\C:\\dir\\spacedir \\*"
        );
        assert_eq!(pattern(r"C:\dir\CON"), r"\\?\C:\dir\CON\*");
        // 祖先が異常名のフォルダーを開く場合も同じ。
        assert_eq!(pattern(r"C:\dotdir.\sub"), r"\\?\C:\dotdir.\sub\*");
    }

    #[test]
    fn strip_verbatim_prefix_restores_the_ordinary_form() {
        fn strip(p: &str) -> String {
            let units: Vec<u16> = p.encode_utf16().collect();
            String::from_utf16_lossy(&strip_verbatim_prefix(&units))
        }
        assert_eq!(strip(r"\\?\C:\foo\bar"), r"C:\foo\bar");
        assert_eq!(strip(r"\\?\UNC\server\share\foo"), r"\\server\share\foo");
        // verbatim でないものは触らない。
        assert_eq!(strip(r"C:\foo\bar"), r"C:\foo\bar");
        assert_eq!(strip(r"\\server\share\foo"), r"\\server\share\foo");
        assert_eq!(strip(""), "");
    }

    /// 何がシェルで指せないか（#1706）。
    ///
    /// **粒度が要点**——`CON` は指せないが `CON.txt` は指せる（実測。拡張子が付くと
    /// kernel32 もシェルも `IFileOperation` も通常のファイルとして扱う）。ここを「語幹が
    /// 予約名」で判定すると、普通に扱える項目まで非シェル経路へ落ちて、ごみ箱送りも
    /// シェル通知も理由なく失われる。
    #[test]
    fn shell_unaddressable_names_are_the_measured_set() {
        use std::ffi::OsString;

        for name in [
            // 末尾のピリオド / スペース（通常名前空間が落とす）
            "dot.", "space ", "a..", "a  ", "CON.", "CON ",
            // 裸の予約デバイス名（大文字小文字は問わない）
            "CON", "con", "PRN", "AUX", "NUL", "COM1", "COM9", "LPT1", "LPT9",
        ] {
            assert!(
                !is_shell_addressable(&OsString::from(name)),
                "{name:?} はシェルで指せない"
            );
        }

        for name in [
            "normal.txt",
            // 予約名 + 拡張子は普通のファイル
            "CON.txt",
            "con.TXT",
            "PRN.txt",
            "COM1.log",
            // 予約名を**含む**だけ
            "CONTACT",
            "COM10",
            "COM0",
            "LPT",
            // 名前の途中のピリオド / スペース
            "a.b",
            "a b",
            ".hidden",
            "..leading",
        ] {
            assert!(
                is_shell_addressable(&OsString::from(name)),
                "{name:?} は普通に指せる"
            );
        }
    }

    /// 祖先が異常名なら配下もシェルでは指せない。`.` / `..` はパスの構文であって名前ではない。
    #[test]
    fn unaddressable_component_looks_at_every_segment() {
        for path in [
            r"C:\dir\dot.",
            r"C:\dot.\child.txt",
            r"C:\dir\CON",
            r"C:\CON\child.txt",
            "C:\\dir\\space ",
        ] {
            assert!(
                has_shell_unaddressable_component(Path::new(path)),
                "{path} は異常名を含む"
            );
        }
        for path in [
            r"C:\dir\normal.txt",
            r"C:\dir\CON.txt",
            // 相対指定はパスの構文。ここを真にすると通常のパスが exact 経路へ落ちる。
            r"C:\foo\.\bar",
            r"C:\foo\..\bar",
            r"C:\foo\bar\..",
        ] {
            assert!(
                !has_shell_unaddressable_component(Path::new(path)),
                "{path} は異常名を含まない"
            );
        }
    }

    /// `exact_wide` は [`file_api_wide`] が**あえて変換しない**ものを変換する（#1706）。
    ///
    /// 2 つの入口の差がこの 1 点だけであることを、同じ入力を並べて固定する。既定側
    /// （`file_api_wide`）が一緒に変換し始めたら #1198 の回帰なので、両方を同時に見る。
    #[test]
    fn exact_wide_converts_what_file_api_wide_leaves_alone() {
        fn exact(p: &str) -> String {
            let w = exact_wide(Path::new(p));
            assert_eq!(w.last(), Some(&0), "NUL 終端されていること");
            String::from_utf16_lossy(&w[..w.len() - 1])
        }

        // 末尾ピリオド / スペースは exact 側だけが verbatim 化する。
        assert_eq!(text(r"C:\foo\bar."), r"C:\foo\bar.");
        assert_eq!(exact(r"C:\foo\bar."), r"\\?\C:\foo\bar.");
        assert_eq!(text("C:\\foo\\bar "), "C:\\foo\\bar ");
        assert_eq!(exact("C:\\foo\\bar "), "\\\\?\\C:\\foo\\bar ");
        assert_eq!(text(r"C:\foo.\bar"), r"C:\foo.\bar");
        assert_eq!(exact(r"C:\foo.\bar"), r"\\?\C:\foo.\bar");
        assert_eq!(exact(r"\\server\share\foo."), r"\\?\UNC\server\share\foo.");

        // 予約名は既定側でも元から変換される（`relies_on_win32_normalization` に掛からない）。
        assert_eq!(text(r"C:\foo\CON"), r"\\?\C:\foo\CON");
        assert_eq!(exact(r"C:\foo\CON"), r"\\?\C:\foo\CON");

        // 変換できないもの（相対・既に verbatim）は exact でもそのまま。
        assert_eq!(exact(r"docs\readme.txt"), r"docs\readme.txt");
        assert_eq!(exact(r"\\?\C:\foo."), r"\\?\C:\foo.");
    }

    /// `exact_path` は `exact_wide` と同じ形を `PathBuf` で返す（`std::fs` へ渡す用）。
    ///
    /// **`std::fs` に通常形式のまま渡してはいけない**——`File::create(r"C:\dir\dot.")` は
    /// 成功するが、できるのは `dot`（実測）。変換を挟まないと、消したい項目ではなく
    /// **正規化後の別の名前**を触ることになる。
    #[test]
    fn exact_path_is_the_form_std_fs_needs() {
        assert_eq!(
            exact_path(Path::new(r"C:\foo\bar.")),
            PathBuf::from(r"\\?\C:\foo\bar.")
        );
        assert_eq!(
            exact_path(Path::new("C:\\foo\\bar ")),
            PathBuf::from("\\\\?\\C:\\foo\\bar ")
        );
        // NUL 終端が混ざっていないこと（`PathBuf` に残ると存在しないパスになる）。
        let p = exact_path(Path::new(r"C:\foo\bar."));
        assert!(!p.to_string_lossy().contains('\0'), "{p:?}");
    }

    /// `existing_item_path` は `existing_item_wide` と同じ選び分けを `PathBuf` で返す（#1727）。
    ///
    /// **`exact_path` と対で見る。** こちらまで一律 verbatim 化したら、`std::fs` を通る読み取り
    /// （`read_timestamps`）が `C:\foo.\bar` のような「通常名前空間なら解決できるパス」を
    /// 取り逃がす＝ #1198 の回帰。異常名だけが exact 側へ倒れること。
    #[test]
    fn existing_item_path_is_the_selection_in_pathbuf_form() {
        // 異常名は verbatim（`exact_path` と同じ形）。
        for p in [
            r"C:\foo\bar.",
            "C:\\foo\\bar ",
            r"C:\foo.\bar",
            r"C:\foo\CON",
        ] {
            assert_eq!(
                existing_item_path(Path::new(p)),
                exact_path(Path::new(p)),
                "{p:?} は名前そのものを指す形になること"
            );
        }
        // 通常名前空間の解決に依存するパスは既定のまま（変換しない）。
        assert_eq!(
            existing_item_path(Path::new(r"C:\foo\.\bar")),
            PathBuf::from(r"C:\foo\.\bar")
        );
        // 普通のパスは長パス対応の verbatim 形になる。
        assert_eq!(
            existing_item_path(Path::new(r"C:\foo\bar")),
            PathBuf::from(r"\\?\C:\foo\bar")
        );
        // NUL 終端が混ざっていないこと（`PathBuf` に残ると存在しないパスになる）。
        let p = existing_item_path(Path::new(r"C:\foo\bar."));
        assert!(!p.to_string_lossy().contains('\0'), "{p:?}");
    }

    /// 判定も変換も未対サロゲートを壊さないこと（#1563）。
    #[test]
    fn abnormal_name_checks_keep_lone_surrogates() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // 未対サロゲート 1 つだけの名前。末尾はピリオドでもスペースでもなく予約名でもない。
        let name = OsString::from_wide(&[0xD800]);
        assert!(is_shell_addressable(&name));

        // 未対サロゲート + 末尾ピリオドは異常名。変換後もサロゲートが残ること。
        let raw = [0x0043, 0x003A, 0x005C, 0xD800, 0x002E]; // `C:\<サロゲート>.`
        let path = OsString::from_wide(&raw);
        assert!(has_shell_unaddressable_component(Path::new(&path)));
        let got = exact_wide(Path::new(&path));
        assert!(!got.contains(&0xFFFD), "置換文字が混ざってはいけない");
        assert!(got.contains(&0xD800), "サロゲートが残ること");
    }

    /// 変換 → 剥がしで元へ戻ること（漏らさない側の往復）。
    #[test]
    fn conversion_round_trips_back_to_the_input() {
        for p in [
            r"C:\foo\bar",
            r"\\server\share\foo",
            r"C:\foo\.\bar",
            r"C:\foo\bar.",
        ] {
            let mut wide = file_api_wide(Path::new(p));
            wide.pop(); // NUL
            let back = String::from_utf16_lossy(&strip_verbatim_prefix(&wide));
            assert_eq!(back, p, "{p} は往復で元へ戻る");
        }
    }

    /// [`short_path`] は実在するものにだけ答え、`\\?\` を漏らさない（#1413）。
    ///
    /// **短縮名そのものは検証しない。** 8.3 の生成はボリューム単位で無効にでき、無効なら
    /// `GetShortPathNameW` は失敗せず短縮の要らない部分をそのまま返す（実測 2026-08-28:
    /// `C:\Windows\System32\drivers\etc\hosts` は入力と同一、`C:\Program Files` は
    /// `C:\PROGRA~1`）。綴りを期待に固定すると、テスト機のボリューム設定を測っているだけの
    /// テストになる。ここで縛るのは**この関数が守ると宣言した 2 つ**——実在しないものには
    /// `None`、返す形に `\\?\` を付けない——に限る。
    #[test]
    fn short_path_answers_only_for_existing_items_and_never_leaks_verbatim() {
        let dir = tempfile::TempDir::new().expect("一時ディレクトリ");
        // 8.3 へ潰れる長さの名前（生成が有効なら `LONGDI~1` 相当になる）。
        let long = dir.path().join("long directory name");
        std::fs::create_dir(&long).expect("作成");

        let got = short_path(&long).expect("実在するので取得できる");
        let text = got.to_string_lossy();
        assert!(
            !text.starts_with(r"\\?\"),
            "アプリの持つ形へ戻すこと（`\\\\?\\` を漏らさない）: {text}"
        );
        assert!(
            text.to_ascii_uppercase().ends_with(
                &long
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_ascii_uppercase()
            ) || text.contains('~'),
            "長形のままか短縮形のどちらかであること: {text}"
        );

        assert!(
            short_path(&long.join("no-such-child")).is_none(),
            "実在しないパスは None"
        );
    }
}
