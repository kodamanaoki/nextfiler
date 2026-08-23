use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use hadris_iso::directory::{DirDateTime, DirectoryRef};
use hadris_iso::file::EntryType;
use hadris_iso::io::LogicalSector;
use hadris_iso::joliet::{JolietLevel, decode_joliet_name};
use hadris_iso::read::{DirEntry, IsoImage};
use hadris_iso::volume::VolumeDescriptor;
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::time::SystemTime;

#[derive(Default)]
pub struct IsoArchiveProvider;

/// ISO 9660 ファイル名のバージョン番号サフィックス（`;1` など）を除去する。
/// `;` 以降が全て ASCII 数字の場合のみ除去し、Rock Ridge 名に含まれる
/// セミコロン（`foo;bar.txt` など）は保持する。
fn strip_version(name: &str) -> &str {
    if let Some(idx) = name.rfind(';')
        && name[idx + 1..].chars().all(|c| c.is_ascii_digit())
    {
        return &name[..idx];
    }
    name
}

/// `DirDateTime`（ISO 9660 の 7 バイト日時形式）を `SystemTime` に変換する。
/// DirDateTime は repr(C) で year/month/day/hour/min/sec/tz_offset の順に格納される。
fn dir_datetime_to_system_time(dt: &DirDateTime) -> Option<SystemTime> {
    // SAFETY: DirDateTime は #[repr(C)] + bytemuck::Pod で、7バイト固定レイアウト。
    let bytes = unsafe { std::slice::from_raw_parts(dt as *const DirDateTime as *const u8, 7) };
    let year = 1900i32 + bytes[0] as i32;
    // bytes[6] は 15 分単位の GMT オフセット（符号付き i8）
    let gmt_offset = bytes[6] as i8;
    naive_to_system_time_with_offset(
        year,
        bytes[1] as u32,
        bytes[2] as u32,
        bytes[3] as u32,
        bytes[4] as u32,
        bytes[5] as u32,
        gmt_offset,
    )
}

/// 日時フィールドと GMT オフセット（15 分単位の符号付き i8）から `SystemTime` を構築する。
fn naive_to_system_time_with_offset(
    year: i32,
    month: u32,
    day: u32,
    h: u32,
    m: u32,
    s: u32,
    gmt_offset: i8,
) -> Option<SystemTime> {
    use chrono::{FixedOffset, TimeZone};
    let offset_secs = gmt_offset as i32 * 15 * 60;
    let tz = FixedOffset::east_opt(offset_secs)?;
    let dt = tz.with_ymd_and_hms(year, month, day, h, m, s).single()?;
    Some(SystemTime::from(dt.with_timezone(&chrono::Utc)))
}

/// 一覧・存在確認・読み取りが共通して使う名前空間（ディレクトリツリー）。
///
/// ISO は同じ内容を複数の名前空間で持てる（ISO 9660 の生名 / Rock Ridge / Joliet）。
/// **どれを見るかを 1 か所で決めて全経路へ配る**——経路ごとに選ぶと、一覧に出た名前で
/// `exists` が引けない・読めないという食い違いが出る。
#[derive(Clone, Copy)]
struct IsoNamespace {
    /// この名前空間のルートディレクトリ。
    root: DirectoryRef,
    /// エントリ名が UCS-2BE（Joliet）で書かれている。
    joliet: bool,
}

impl IsoNamespace {
    /// 使う名前空間を決める。
    ///
    /// 優先順は Rock Ridge → Joliet → ISO 9660 の生名。`hadris-iso` の
    /// `RootDirs::best_choice()` が持つ序列と同じだが、**条件をここに書き下す**——
    /// あちらの順位は公開されていない係数表（`EntryType::usefulness`）で決まるので、
    /// `Ord` に委ねると上流が係数を変えたときに黙って別の名前空間へ移る。
    ///
    /// Rock Ridge を Joliet より上に置くのは、NM が全エントリに入るのが普通で、
    /// Joliet の 64 文字上限も受けないため（両方持つ ISO で実測）。
    fn select(image: &IsoImage<File>) -> Self {
        let best = image.root_dir();
        let entry_type = best.entry_type();

        // クレートが Joliet として検出できていれば、変わるのは名前の読み方だけ。
        if matches!(entry_type, EntryType::Joliet { .. }) {
            return Self {
                root: best.dir_ref(),
                joliet: true,
            };
        }
        if entry_type.supports_rrip() {
            return Self {
                root: best.dir_ref(),
                joliet: false,
            };
        }

        match find_joliet_root(image) {
            Some(root) => Self { root, joliet: true },
            None => Self {
                root: best.dir_ref(),
                joliet: false,
            },
        }
    }

    /// エントリの表示名を返す。
    ///
    /// RRIP 代替名（NM entry）がある場合はそのまま返す。セミコロンを含む名前も有効なため
    /// strip_version を適用しない。生名の場合のみバージョン番号サフィックスを除去する。
    ///
    /// `joliet` のときに RRIP 名が混ざることはない——`hadris-iso` は SUSP を検出したときしか
    /// `DirEntry::rrip` を組まず、[`Self::select`] が Joliet を選ぶのは RRIP が無いときだけ。
    /// つまり Joliet レコードの system use 領域が SUSP と誤読されて偽の名前が出る余地は無い。
    fn display_name(&self, entry: &DirEntry) -> String {
        if let Some(ref rrip) = entry.rrip
            && let Some(ref nm) = rrip.alternate_name
        {
            return nm.clone();
        }
        let raw = if self.joliet {
            // Joliet 名は UCS-2BE。`decode_joliet_name` は `;1` を**復号前のバイト列の
            // 上で**落とすので、ここへ来る時点で残っているのは他の版数だけ。
            decode_joliet_name(entry.record.name())
        } else {
            String::from_utf8_lossy(entry.record.name()).into_owned()
        };
        strip_version(&raw).to_string()
    }
}

/// Joliet の SVD をボリューム記述子から自前で探し、そのルートディレクトリを返す。
///
/// `hadris-iso` の検出は `JolietLevel::escape_sequence()`——32 バイトを**スペース埋め**で
/// 返す——と生の 32 バイトを丸ごと比較する。ところが実際の ISO は同じ欄を **NUL 埋め**で
/// 書く（Windows の IMAPI2FS 製で実測: `25 2f 45 00 00 …`）。よって一致せず、Joliet は
/// 常に見落とされる（#1842）。同じクレートの `JolietLevel::from_escape_sequence()` は
/// 先頭 3 バイトだけを見るので正しく、ここではそちらを使う。
///
/// 複数の SVD があれば水準の高いほうを採る。
fn find_joliet_root(image: &IsoImage<File>) -> Option<DirectoryRef> {
    let mut best: Option<(JolietLevel, DirectoryRef)> = None;

    for descriptor in image.read_volume_descriptors() {
        // 読めなくなったら打ち切る。`VolumeDescriptorIter` は失敗しても終端フラグを
        // 立てないので、`continue` にするとセクターを進めながら回り続ける。
        let Ok(descriptor) = descriptor else { break };
        let VolumeDescriptor::Supplementary(svd) = descriptor else {
            continue;
        };
        // version 2 は ISO 9660:1999 の拡張記述子（EVD）で Joliet ではない。
        if svd.header.version != 1 {
            continue;
        }
        let Some(level) = JolietLevel::from_escape_sequence(&svd.escape_sequences) else {
            continue;
        };
        if best.is_some_and(|(current, _)| current >= level) {
            continue;
        }
        best = Some((
            level,
            DirectoryRef {
                extent: LogicalSector(
                    svd.dir_record.header.extent.read() as usize
                        + svd.dir_record.header.extended_attr_record as usize,
                ),
                size: svd.dir_record.header.data_len.read() as usize,
            },
        ));
    }

    best.map(|(_, root)| root)
}

/// エントリの最終更新日時を返す。RRIP の TF タイムスタンプがあればそれを優先する。
fn entry_last_modified(entry: &DirEntry) -> Option<SystemTime> {
    if let Some(ref rrip) = entry.rrip
        && let Some(ref ts) = rrip.timestamps
        && let Some(ref mtime) = ts.modify
        && let Some(t) = naive_to_system_time_with_offset(
            mtime.year as i32,
            mtime.month as u32,
            mtime.day as u32,
            mtime.hour as u32,
            mtime.minute as u32,
            mtime.second as u32,
            mtime.gmt_offset,
        )
    {
        return Some(t);
    }
    dir_datetime_to_system_time(&entry.header().date_time)
}

/// ディレクトリを再帰的にたどり、全エントリをフラットに収集する。
fn collect_entries_recursive(
    entries: &mut Vec<ArchiveEntry>,
    image: &IsoImage<File>,
    namespace: IsoNamespace,
    dir_ref: DirectoryRef,
    parent_path: &str,
) {
    let dir = image.open_dir(dir_ref);
    for item in dir.entries() {
        let Ok(item) = item else { continue };
        if item.is_special() {
            continue;
        }
        let name = namespace.display_name(&item);
        let path = if parent_path.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", parent_path, name)
        };

        if item.is_directory() {
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: true,
                size: 0,
                compressed_size: 0,
                last_modified: None,
            });
            if let Ok(sub_ref) = item.as_dir_ref(image) {
                collect_entries_recursive(entries, image, namespace, sub_ref, &path);
            }
        } else {
            let size = item.total_size();
            let last_modified = entry_last_modified(&item);
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: false,
                size,
                compressed_size: size,
                last_modified,
            });
        }
    }
}

/// 内部パス文字列（`/` 区切り）を正規化してコンポーネントのスライスを返す。
/// 空文字列はルートを意味し、空の Vec を返す。
fn path_components(internal_path: &str) -> Vec<&str> {
    let trimmed = internal_path.trim_matches('/');
    if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    }
}

/// 指定パスのディレクトリを開く。空パスはルートを指す。
/// 見つからない場合は `None` を返す。
fn open_dir_at<'a>(
    image: &'a IsoImage<File>,
    namespace: IsoNamespace,
    internal_path: &str,
) -> Option<hadris_iso::read::IsoDir<'a, File>> {
    let components = path_components(internal_path);
    if components.is_empty() {
        return Some(image.open_dir(namespace.root));
    }

    // ルートから各コンポーネントをたどる
    let mut current_ref = namespace.root;
    for component in &components {
        let dir = image.open_dir(current_ref);
        let mut found = false;
        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            if item.is_directory() {
                let name = namespace.display_name(&item);
                if name.eq_ignore_ascii_case(component) {
                    current_ref = item.as_dir_ref(image).ok()?;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return None;
        }
    }
    Some(image.open_dir(current_ref))
}

impl ArchiveProvider for IsoArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["iso"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let image =
            IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
        let namespace = IsoNamespace::select(&image);
        let mut entries = Vec::new();
        collect_entries_recursive(&mut entries, &image, namespace, namespace.root, "");
        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let path_str = internal_path.to_string_lossy().replace('\\', "/");
        let path_str = path_str.trim_matches('/').to_string();

        let file = File::open(archive_path).map_err(AppError::Io)?;
        let image =
            IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string().into()))?;

        let namespace = IsoNamespace::select(&image);
        let dir = open_dir_at(&image, namespace, &path_str).ok_or_else(|| {
            AppError::ArchiveError(format!("Directory not found: {path_str}").into())
        })?;

        let parent_prefix = if path_str.is_empty() {
            String::new()
        } else {
            format!("{}/", path_str)
        };

        let mut seen = HashSet::new();
        let mut entries = Vec::new();

        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            let name = namespace.display_name(&item);
            if !seen.insert(name.clone()) {
                continue;
            }
            if item.is_directory() {
                entries.push(ArchiveEntry {
                    name: name.clone(),
                    path: format!("{}{}", parent_prefix, name),
                    is_dir: true,
                    size: 0,
                    compressed_size: 0,
                    last_modified: None,
                });
            } else {
                let size = item.total_size();
                let last_modified = entry_last_modified(&item);
                entries.push(ArchiveEntry {
                    name: name.clone(),
                    path: format!("{}{}", parent_prefix, name),
                    is_dir: false,
                    size,
                    compressed_size: size,
                    last_modified,
                });
            }
        }

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let path_str = entry_path.to_string_lossy().replace('\\', "/");
        let path_str = path_str.trim_matches('/').to_string();

        if path_str.is_empty() {
            return true;
        }

        let Ok(file) = File::open(archive_path) else {
            return false;
        };
        let Ok(image) = IsoImage::open(file) else {
            return false;
        };

        // 最後のコンポーネントをターゲットとして、親ディレクトリのエントリを走査する
        let components = path_components(&path_str);
        let (parent_path, target_name) = if components.len() == 1 {
            ("", components[0])
        } else {
            let idx = path_str.rfind('/').unwrap();
            (&path_str[..idx], components[components.len() - 1])
        };

        let namespace = IsoNamespace::select(&image);
        let Some(dir) = open_dir_at(&image, namespace, parent_path) else {
            return false;
        };

        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            let name = namespace.display_name(&item);
            if name.eq_ignore_ascii_case(target_name) {
                return true;
            }
        }

        false
    }

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, None)
    }

    /// ISO は非圧縮なので展開比による増幅は無いが、`read_file()` はディレクトリレコードの
    /// 申告サイズぶんのバッファを**読む前に確保する**（`vec![0u8; total_size()]`）。嘘の
    /// `data_len` で巨大な確保を起こせるため、`limit` を超える分は確保も読み取りもしない
    /// （#1091）。extent を辿って必要なぶんだけ範囲読みする。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, Some(limit))
    }
}

/// エントリ内容を読む。`limit` が `Some` なら先頭 `limit` バイトまで。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: Option<u64>,
) -> Result<Vec<u8>, AppError> {
    let path_str = entry_path.to_string_lossy().replace('\\', "/");
    let path_str = path_str.trim_matches('/').to_string();

    let file = File::open(archive_path).map_err(AppError::Io)?;
    let image = IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string().into()))?;

    let components = path_components(&path_str);
    let (parent_path, target_name) = if components.len() == 1 {
        ("".to_string(), components[0].to_string())
    } else {
        let idx = path_str.rfind('/').unwrap();
        (
            path_str[..idx].to_string(),
            components[components.len() - 1].to_string(),
        )
    };

    let namespace = IsoNamespace::select(&image);
    let dir = open_dir_at(&image, namespace, &parent_path)
        .ok_or_else(|| AppError::ArchiveError(format!("Entry not found: {path_str}").into()))?;

    for item in dir.entries() {
        let Ok(item) = item else { continue };
        if item.is_special() || item.is_directory() {
            continue;
        }
        let name = namespace.display_name(&item);
        if name.eq_ignore_ascii_case(&target_name) {
            return match limit {
                None => image
                    .read_file(&item)
                    .map_err(|e| AppError::ArchiveError(e.to_string().into())),
                Some(limit) => read_entry_prefix(&image, &item, limit),
            };
        }
    }

    Err(AppError::ArchiveError(
        format!("Entry not found: {path_str}").into(),
    ))
}

/// ISO 9660 の論理セクタ長（バイト）。`hadris_iso` がファイルデータの位置計算に使う値と同じ。
const ISO_SECTOR_SIZE: u64 = 2048;

/// `hadris_iso` の I/O エラーを `std::io::Error` へ戻す。
///
/// `read_bytes_at` は `hadris-iso` 1.x では `std::io::Error` をそのまま返していたが、
/// 2.x は移植可能な `ErrorKind` へ潰した独自のエラー型を返す（`Error::erase`。no_std でも
/// 使えるようにするため元のエラーは保持しない）。ここで対応する `std::io::ErrorKind` へ
/// 戻し、文言は `Display` から拾う——**この経路のエラー面を `AppError::Io` のまま保つ**
/// ため。[`read_entry_limited`] 側の `read_file` が `AppError::ArchiveError` なのは、
/// そちらが元から書庫の解析エラーも混ざる経路だからで、揃える対象ではない。
fn iso_io_error(error: hadris_iso::Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::from(error.kind()), error.to_string())
}

/// エントリの先頭 `limit` バイトまでを extent を辿って読む。
///
/// 確保するのは `min(申告サイズ, limit)` ぶんだけなので、`data_len` が嘘でも過大な確保に
/// ならない（多重 extent のファイルにも対応する）。
fn read_entry_prefix(
    image: &IsoImage<File>,
    entry: &DirEntry,
    limit: u64,
) -> Result<Vec<u8>, AppError> {
    let wanted = entry.total_size().min(limit);
    let wanted = usize::try_from(wanted)
        .map_err(|_| AppError::ArchiveError("iso entry prefix does not fit in memory".into()))?;

    let mut buffer = vec![0u8; wanted];
    let mut offset = 0usize;
    for extent in entry.extents() {
        if offset >= buffer.len() {
            break;
        }
        let take = (extent.length as usize).min(buffer.len() - offset);
        image
            .read_bytes_at(
                extent.sector.0 as u64 * ISO_SECTOR_SIZE,
                &mut buffer[offset..offset + take],
            )
            .map_err(|e| AppError::Io(iso_io_error(e)))?;
        offset += take;
    }
    // 申告より実 extent が短ければ読めた分だけ返す。
    buffer.truncate(offset);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::archive_entry_test_support::summarize;

    fn fixture_path() -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures/test.iso");
        path
    }

    // --- `tests/fixtures/test.iso` の中身（静的にコミット済みなので期待値は固定できる） ---
    //
    // Rock Ridge の代替名は持たないため表示名は ISO 9660 生名側を通り、大文字のまま
    // バージョン番号サフィックス（`HELLO.TXT;1` の `;1`）だけが落ちる。
    // ISO はディレクトリを明示的なレコードとして持つので `SUBDIR` 自身もエントリになる。
    // 非圧縮フォーマットなので `compressed_size` は `size` と同値。

    const ROOT_FILE: &str = "HELLO.TXT";
    const ROOT_FILE_CONTENT: &[u8] = b"Hello, ISO 9660!\n";
    const SUBDIR: &str = "SUBDIR";
    const INNER_FILE: &str = "INNER.TXT";
    const INNER_PATH: &str = "SUBDIR/INNER.TXT";
    const INNER_CONTENT: &[u8] = b"Inner file content.\n";

    /// フィクスチャに存在しない名前。否定側の検証に使う。
    const MISSING: &str = "NONEXISTENT_XYZ.TXT";

    fn root_file_size() -> u64 {
        ROOT_FILE_CONTENT.len() as u64
    }

    fn inner_file_size() -> u64 {
        INNER_CONTENT.len() as u64
    }

    #[test]
    fn test_supports() {
        let provider = IsoArchiveProvider;
        assert!(provider.supports(Path::new("image.iso")));
        assert!(provider.supports(Path::new("IMAGE.ISO")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    /// 全エントリをフラットに列挙する。並び替えはせずイメージのレコード順にたどり、
    /// ディレクトリは自身を push してから中へ再帰する。このフィクスチャではルートの
    /// レコードが `SUBDIR` → `HELLO.TXT` の順なので、間に `SUBDIR` の中身が挟まる。
    #[test]
    fn test_iso_list_entries() {
        let entries = IsoArchiveProvider.list_entries(&fixture_path()).unwrap();

        // list_entries の name はルートからのフルパス（= path と同値）。
        assert_eq!(
            summarize(&entries),
            vec![
                (SUBDIR, SUBDIR, true, 0, 0),
                (
                    INNER_PATH,
                    INNER_PATH,
                    false,
                    inner_file_size(),
                    inner_file_size()
                ),
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_iso_list_directory_root() {
        let entries = IsoArchiveProvider
            .list_directory(&fixture_path(), Path::new(""))
            .unwrap();

        // ルート直下はディレクトリが先、その中で名前順。
        assert_eq!(
            summarize(&entries),
            vec![
                (SUBDIR, SUBDIR, true, 0, 0),
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_iso_list_directory_subdir() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        let sub = provider
            .list_directory(&iso_path, Path::new(SUBDIR))
            .unwrap();

        // list_directory の name は直下のエントリ名だけ、path はルートからのフルパス。
        assert_eq!(
            summarize(&sub),
            vec![(
                INNER_FILE,
                INNER_PATH,
                false,
                inner_file_size(),
                inner_file_size()
            )]
        );

        // ディレクトリの照合は大文字小文字を区別しない（ISO 9660 の生名は大文字だが、
        // 利用者が入力する内部パスの表記は揃わないため）。
        let lowercase = provider
            .list_directory(&iso_path, Path::new(&SUBDIR.to_lowercase()))
            .unwrap();
        assert_eq!(
            lowercase
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            vec![INNER_FILE]
        );

        assert!(
            provider
                .list_directory(&iso_path, Path::new("NO_SUCH_DIR"))
                .is_err(),
            "存在しないディレクトリの列挙はエラーにすべき"
        );
    }

    #[test]
    fn test_iso_exists_root() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        assert!(provider.exists(&iso_path, Path::new("")));
    }

    #[test]
    fn test_iso_exists_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        // ルート直下のファイル・ディレクトリ・その配下のファイルをそれぞれ明示的に見る。
        for path in [ROOT_FILE, SUBDIR, INNER_PATH] {
            assert!(
                provider.exists(&iso_path, Path::new(path)),
                "{path} はフィクスチャに存在する"
            );
        }

        assert!(!provider.exists(&iso_path, Path::new(MISSING)));
        assert!(
            !provider.exists(&iso_path, Path::new(&format!("{SUBDIR}/{MISSING}"))),
            "親ディレクトリが存在しても、その配下に無い名前は存在しない"
        );
        assert!(
            !provider.exists(&iso_path, Path::new(&format!("{MISSING}/{INNER_FILE}"))),
            "親ディレクトリを解決できない場合も存在しない"
        );
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ返す（#1091）。
    ///
    /// `read_file()` は申告サイズぶんのバッファを読む前に確保するため、bounded 経路は
    /// extent を辿って必要なぶんだけ読む。全量読みの先頭と一致することを確認する。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        let entries = provider.list_entries(&iso_path).unwrap();
        let file_entry = entries
            .iter()
            .find(|e| !e.is_dir && e.size > 4)
            .expect("fixture should contain a file entry");

        let whole = provider
            .read_entry(&iso_path, Path::new(&file_entry.path))
            .expect("read_entry");
        let prefix = provider
            .read_entry_bounded(&iso_path, Path::new(&file_entry.path), 4)
            .expect("read_entry_bounded");

        assert_eq!(prefix.len(), 4);
        assert_eq!(prefix, whole[..4]);

        // 上限がエントリ全体より大きければ切り詰めない。
        let all = provider
            .read_entry_bounded(&iso_path, Path::new(&file_entry.path), 1 << 20)
            .expect("read_entry_bounded");
        assert_eq!(all, whole);
    }

    /// エントリ内容を最後まで読む。
    ///
    /// このテストは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
    /// アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
    /// の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#709）。
    #[test]
    fn test_iso_read_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        assert_eq!(
            provider
                .read_entry(&iso_path, Path::new(ROOT_FILE))
                .unwrap(),
            ROOT_FILE_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(&iso_path, Path::new(INNER_PATH))
                .unwrap(),
            INNER_CONTENT
        );

        assert!(
            provider.read_entry(&iso_path, Path::new(MISSING)).is_err(),
            "存在しないエントリの読み取りはエラーにすべき"
        );
        assert!(
            provider.read_entry(&iso_path, Path::new(SUBDIR)).is_err(),
            "ディレクトリはファイルとして読めない"
        );
    }

    // --- Joliet 名前空間（#1842） ---
    //
    // フィクスチャはリポジトリに置かず、`hadris-iso` の書き出し（既定 feature の `write`）で
    // その場から作る（`docs/dev/development/archive_providers.md` の方針）。壊れ方が 2 つ
    // あり、**分けるのは埋め方 1 つだけ**なので生成のほうが対照を作りやすい:
    //
    // 1. エスケープシーケンス欄が **NUL 埋め**（実 ISO の形）だと `hadris-iso` は Joliet を
    //    検出できず、ISO 9660 の生名＝ 8.3 に化ける。非 ASCII は復元不能に潰れる。
    // 2. **スペース埋め**（`hadris-iso` 自身の書き出し）だと検出はできるが、名前を
    //    `from_utf8_lossy` で読むと UCS-2BE が NUL 混じりの別物になる。
    //
    // どちらの ISO でも見える姿は同じでなければならないので、期待値は
    // [`assert_joliet_view`] に 1 つだけ持つ。

    use hadris_iso::file::JOLIET_MAX_NAME_CHARS;
    use hadris_iso::read::PathSeparator;
    use hadris_iso::write::options::{BaseIsoLevel, CreationFeatures, IsoFormatOptions};
    use hadris_iso::write::{File as IsoFile, InputFiles, IsoImageWriter};
    use std::sync::Arc;

    const JOLIET_LONG: &str = "Long File Name With Spaces.txt";
    const JOLIET_LONG_CONTENT: &[u8] = b"long ascii";
    /// 8.3 に落ちると `______~1.TXT` のように**復元不能**になる名前。
    const JOLIET_JA: &str = "日本語ファイル名.txt";
    const JOLIET_JA_CONTENT: &[u8] = b"japanese";
    /// 8.3 のままでも壊れない名前。Joliet の復号が短い名前を傷つけないことの対照。
    const JOLIET_PLAIN: &str = "SHORT.TXT";
    const JOLIET_PLAIN_CONTENT: &[u8] = b"short";
    const JOLIET_DIR: &str = "Sub Folder With Long Name";
    const JOLIET_INNER: &str = "Inner Long Name.txt";
    const JOLIET_INNER_CONTENT: &[u8] = b"inner";

    /// Joliet の識別子は 64 文字で切られるが、Rock Ridge の NM は切られない。
    /// **64 文字を超える名前は 2 つの名前空間を区別できる唯一の観測点**で、
    /// これが無いと「Joliet へ倒れた」変異が同じ名前を返して素通りする。
    const RRIP_LONG: &str =
        "Rock Ridge keeps this whole name while Joliet would truncate it at 64.txt";
    const RRIP_LONG_CONTENT: &[u8] = b"rrip";

    fn joliet_inner_path() -> String {
        format!("{JOLIET_DIR}/{JOLIET_INNER}")
    }

    fn joliet_input_files() -> Vec<IsoFile> {
        vec![
            IsoFile::File {
                name: Arc::new(JOLIET_LONG.to_string()),
                contents: JOLIET_LONG_CONTENT.to_vec(),
            },
            IsoFile::File {
                name: Arc::new(JOLIET_JA.to_string()),
                contents: JOLIET_JA_CONTENT.to_vec(),
            },
            IsoFile::File {
                name: Arc::new(JOLIET_PLAIN.to_string()),
                contents: JOLIET_PLAIN_CONTENT.to_vec(),
            },
            IsoFile::Directory {
                name: Arc::new(JOLIET_DIR.to_string()),
                children: vec![IsoFile::File {
                    name: Arc::new(JOLIET_INNER.to_string()),
                    contents: JOLIET_INNER_CONTENT.to_vec(),
                }],
            },
        ]
    }

    /// Joliet 付きの ISO を組み立てる。`rock_ridge` を立てると Rock Ridge も同時に載る。
    fn build_iso(files: Vec<IsoFile>, rock_ridge: bool) -> Vec<u8> {
        let options = IsoFormatOptions {
            volume_name: "TESTVOL".to_string(),
            system_id: None,
            volume_set_id: None,
            publisher_id: None,
            preparer_id: None,
            application_id: None,
            sector_size: 2048,
            path_separator: PathSeparator::ForwardSlash,
            strict_charset: false,
            features: CreationFeatures {
                filenames: BaseIsoLevel::Level1 {
                    supports_lowercase: false,
                    supports_rrip: rock_ridge,
                },
                long_filenames: false,
                joliet: Some(JolietLevel::Level3),
                rock_ridge: rock_ridge.then(Default::default),
                el_torito: None,
                hybrid_boot: None,
            },
        };

        let input = InputFiles {
            path_separator: PathSeparator::ForwardSlash,
            files,
        };
        IsoImageWriter::create(std::io::Cursor::new(Vec::new()), input, options)
            .expect("Joliet 付きの ISO を生成できる")
            .into_inner()
    }

    /// ISO 9660 の論理セクターのうち、ボリューム記述子列が始まる位置。
    const FIRST_DESCRIPTOR_SECTOR: usize = 16;
    /// ボリューム記述子の先頭からエスケープシーケンス欄までのバイト数
    /// （ヘッダー 7 + flags 1 + system_id 32 + volume_id 32 + unused 8 + volume_space_size 8）。
    const ESCAPE_SEQUENCES_OFFSET: usize = 88;

    /// SVD のエスケープシーケンス欄の埋めをスペースから NUL へ書き換え、書き換えた数を返す。
    ///
    /// `hadris-iso` の書き出しはスペース埋めなので、**実 ISO と同じ形にするのはここだけ**。
    /// Windows の IMAPI2FS 製の ISO を生バイトで測ると `25 2f 45 00 00 …` になっている。
    fn nul_pad_escape_sequences(image: &mut [u8]) -> usize {
        let mut patched = 0usize;
        let mut sector = FIRST_DESCRIPTOR_SECTOR;
        loop {
            let base = sector * ISO_SECTOR_SIZE as usize;
            assert!(
                base + ISO_SECTOR_SIZE as usize <= image.len(),
                "終端記述子に当たる前にイメージが尽きた"
            );
            assert_eq!(
                &image[base + 1..base + 6],
                b"CD001",
                "セクター {sector} がボリューム記述子ではない"
            );
            // 0xFF = 終端記述子、0x02 = SVD。version は SVD の 7 バイト目。
            match image[base] {
                0xFF => break,
                0x02 if image[base + 6] == 1 => {
                    let field = base + ESCAPE_SEQUENCES_OFFSET;
                    // 埋めが既にスペースでなければ、この書き換えは対照を作れていない
                    // ——上流が書き出しを変えたら 2 つの ISO が同じ物になり、
                    // 「検出できる側」の検査が黙って消える。
                    assert!(
                        image[field + 3..field + 32].iter().all(|b| *b == b' '),
                        "エスケープシーケンス欄がスペース埋めで書かれていない"
                    );
                    // 先頭 3 バイト（`%/E` など）はそのまま、残りの埋めだけを潰す。
                    image[field + 3..field + 32].fill(0);
                    patched += 1;
                }
                _ => {}
            }
            sector += 1;
        }
        patched
    }

    fn write_iso(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).expect("ISO を書き出せる");
        path
    }

    /// Joliet の名前空間が使われているときに見えるべき姿。
    ///
    /// 一覧・下位ディレクトリ・存在確認・読み取りの 4 経路すべてを通す——**どれか 1 つが
    /// 別の名前空間を見ていると、一覧に出た名前で開けないという形で壊れる**ため。
    fn assert_joliet_view(iso_path: &Path) {
        let provider = IsoArchiveProvider;
        let inner_path = joliet_inner_path();
        let long_size = JOLIET_LONG_CONTENT.len() as u64;
        let ja_size = JOLIET_JA_CONTENT.len() as u64;
        let plain_size = JOLIET_PLAIN_CONTENT.len() as u64;
        let inner_size = JOLIET_INNER_CONTENT.len() as u64;

        // ルート直下はディレクトリが先、その中で名前順。
        assert_eq!(
            summarize(&provider.list_directory(iso_path, Path::new("")).unwrap()),
            vec![
                (JOLIET_DIR, JOLIET_DIR, true, 0, 0),
                (JOLIET_LONG, JOLIET_LONG, false, long_size, long_size),
                (JOLIET_PLAIN, JOLIET_PLAIN, false, plain_size, plain_size),
                (JOLIET_JA, JOLIET_JA, false, ja_size, ja_size),
            ]
        );

        assert_eq!(
            summarize(
                &provider
                    .list_directory(iso_path, Path::new(JOLIET_DIR))
                    .unwrap()
            ),
            vec![(
                JOLIET_INNER,
                inner_path.as_str(),
                false,
                inner_size,
                inner_size
            )]
        );

        // フラット列挙はレコード順のままなので、並べ替えてから突き合わせる
        // （順序は書き出し側の都合で、こちらの契約ではない）。
        let mut flat = provider.list_entries(iso_path).unwrap();
        flat.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            summarize(&flat),
            vec![
                (JOLIET_LONG, JOLIET_LONG, false, long_size, long_size),
                (JOLIET_PLAIN, JOLIET_PLAIN, false, plain_size, plain_size),
                (JOLIET_DIR, JOLIET_DIR, true, 0, 0),
                (
                    inner_path.as_str(),
                    inner_path.as_str(),
                    false,
                    inner_size,
                    inner_size
                ),
                (JOLIET_JA, JOLIET_JA, false, ja_size, ja_size),
            ]
        );

        assert!(provider.exists(iso_path, Path::new(JOLIET_LONG)));
        assert!(provider.exists(iso_path, Path::new(JOLIET_JA)));
        assert!(provider.exists(iso_path, Path::new(&inner_path)));

        assert_eq!(
            provider.read_entry(iso_path, Path::new(JOLIET_JA)).unwrap(),
            JOLIET_JA_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(iso_path, Path::new(&inner_path))
                .unwrap(),
            JOLIET_INNER_CONTENT
        );
    }

    /// 実 ISO の形——エスケープシーケンス欄が NUL 埋め——でも Joliet を使う（#1842）。
    ///
    /// `hadris-iso` の検出は 32 バイトを丸ごと比較するので、ここは常に見落とされる。
    /// 自前で SVD を拾わないと、名前は 8.3 に化けて非 ASCII は復元不能になる。
    #[test]
    fn joliet_is_used_when_the_escape_field_is_nul_padded() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = build_iso(joliet_input_files(), false);
        assert_eq!(
            nul_pad_escape_sequences(&mut bytes),
            1,
            "書き換える SVD がちょうど 1 つ無いと、この検査は元の（スペース埋めの）ISO を見ている"
        );
        let iso_path = write_iso(&dir, "nul_padded.iso", &bytes);

        assert_joliet_view(&iso_path);
    }

    /// エスケープシーケンス欄がスペース埋めなら `hadris-iso` は Joliet を検出できるが、
    /// 名前は UCS-2BE なので `from_utf8_lossy` では読めない（#1842 の 2 層目）。
    ///
    /// 埋め方が違うだけで見える姿は同じでなければならない。
    #[test]
    fn joliet_names_are_decoded_when_the_crate_detects_the_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = build_iso(joliet_input_files(), false);
        let iso_path = write_iso(&dir, "space_padded.iso", &bytes);

        assert_joliet_view(&iso_path);
    }

    /// Rock Ridge と Joliet の両方を持つ ISO では Rock Ridge を使う。
    ///
    /// NM は全エントリに入り 64 文字上限も受けないため、Joliet より情報が多い。
    /// 名前が 64 文字を超えていれば、Joliet へ倒れた場合は切り詰められた名前が返る。
    #[test]
    fn rock_ridge_wins_over_joliet() {
        assert!(
            RRIP_LONG.chars().count() > JOLIET_MAX_NAME_CHARS,
            "名前が Joliet の上限以下だと 2 つの名前空間が同じ答えを返し、この検査は空回りする"
        );

        let dir = tempfile::tempdir().unwrap();
        let bytes = build_iso(
            vec![IsoFile::File {
                name: Arc::new(RRIP_LONG.to_string()),
                contents: RRIP_LONG_CONTENT.to_vec(),
            }],
            true,
        );
        let iso_path = write_iso(&dir, "rock_ridge.iso", &bytes);

        let size = RRIP_LONG_CONTENT.len() as u64;
        assert_eq!(
            summarize(
                &IsoArchiveProvider
                    .list_directory(&iso_path, Path::new(""))
                    .unwrap()
            ),
            vec![(RRIP_LONG, RRIP_LONG, false, size, size)]
        );
        assert_eq!(
            IsoArchiveProvider
                .read_entry(&iso_path, Path::new(RRIP_LONG))
                .unwrap(),
            RRIP_LONG_CONTENT
        );
    }
}
