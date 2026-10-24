use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, failure_or_io,
};
use hadris_iso::directory::{DirDateTime, DirectoryRef};
use hadris_iso::file::EntryType;
use hadris_iso::io::LogicalSector;
use hadris_iso::joliet::{JolietLevel, decode_joliet_name};
use hadris_iso::read::{DirEntry, IsoImage};
use hadris_iso::volume::VolumeDescriptor;
use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

mod udf;

#[derive(Default)]
pub struct IsoArchiveProvider;

/// `Read + Seek` の読み口（[`SharedSource`] が箱に入れる型）。
trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// UDF の試行と ISO 9660 の試行で**共有する** 1 本の読み口（#2088）。
///
/// `UdfVolume::open` も `IsoImage::open` も読み口を値で受け取って所有するので、素朴に書くと
/// UDF で開けなかったときに ISO 9660 のためにもう 1 回ファイルを開くことになる（以前は
/// そうしていた）。`Rc<RefCell<_>>` の複製を両方へ渡せば open は 1 回で済み、読み口の失敗の
/// 記録（[`SourceFailure`]）も 1 つで両方の試行を覆う。同時に借りる者はいない——
/// `IsoView` は UDF か ISO 9660 のどちらか 1 つだけを持ち、`read` / `seek` の呼び出しの
/// 中でしか借りない。
#[derive(Clone)]
struct SharedSource<'a>(Rc<RefCell<dyn ReadSeek + 'a>>);

impl<'a> SharedSource<'a> {
    fn new(source: impl ReadSeek + 'a) -> Self {
        Self(Rc::new(RefCell::new(source)))
    }
}

impl Read for SharedSource<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().read(buf)
    }
}

impl Seek for SharedSource<'_> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.borrow_mut().seek(pos)
    }
}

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

/// 一覧・存在確認・読み取りが共通して使う名前空間。
///
/// ISO は同じ内容を複数の名前空間で持てる（UDF / ISO 9660 の生名 / Rock Ridge / Joliet）。
/// **どれを見るかを 1 か所で決めて全経路へ配る**——経路ごとに選ぶと、一覧に出た名前で
/// `exists` が引けない・読めないという食い違いが出る。その 1 か所が [`IsoView::open`]。
enum IsoView<'a> {
    /// UDF 名前空間（#1856）。走査と読み取りは [`udf`] が持つ。
    Udf(udf::UdfView<'a>),
    /// ISO 9660 系。`namespace` が生名 / Rock Ridge / Joliet のどれを読むかを持つ。
    Iso9660 {
        image: IsoImage<SharedSource<'a>>,
        namespace: IsoNamespace,
        /// 読み口の失敗の記録。走査・読み取りの失敗を「壊れている」「読めない 1 件」と
        /// 見なす前に見る（#2088）。
        failure: SourceFailure,
    },
}

/// 走査が読めなかった 1 件を**飛ばしてよいか**（#2088。zip の `skip_or_io` と同じ規則）。
///
/// 壊れたレコードは従来どおり飛ばすが、読み口が自分の失敗を記録していれば出所は環境側で、
/// 飛ばすと瞬断が「不完全な一覧」「存在しない」に化ける。そのときは `Err(Io)` を返す。
fn skip_or_io(failure: &SourceFailure) -> Result<(), AppError> {
    match failure.take() {
        Some(io) => Err(AppError::Io(io)),
        None => Ok(()),
    }
}

/// ISO 9660 系のどの名前空間を読むか。
#[derive(Clone, Copy)]
struct IsoNamespace {
    /// この名前空間のルートディレクトリ。
    root: DirectoryRef,
    /// エントリ名が UCS-2BE（Joliet）で書かれている。
    joliet: bool,
}

/// 名前空間に依らないディレクトリの指し先。
#[derive(Clone, Copy)]
enum DirRef {
    Udf(udf::IcbRef),
    Iso9660(DirectoryRef),
}

impl DirRef {
    /// このディレクトリの同一性。走査が同じディレクトリへ戻ったことを見るために使う。
    fn id(&self) -> u64 {
        match self {
            DirRef::Udf(icb) => icb.logical_block_num as u64,
            DirRef::Iso9660(dir) => dir.extent.0 as u64,
        }
    }
}

/// 名前空間に依らないエントリ 1 件。
struct ViewEntry {
    name: String,
    is_dir: bool,
    size: u64,
    last_modified: Option<SystemTime>,
    body: EntryBody,
}

/// エントリの中身へ辿り着くための、名前空間ごとの手掛かり。
///
/// ISO 9660 側を箱に入れているのは、`DirEntry` が RRIP のメタデータと追加 extent の
/// `Vec` を抱えていて、UDF 側（ICB 16 バイト）との差が大きいため。
enum EntryBody {
    Udf(udf::IcbRef),
    Iso9660(Box<DirEntry>),
}

impl<'a> IsoView<'a> {
    /// 使う名前空間を決める。**優先順を書き下すのはここだけ**。
    ///
    /// 順は **UDF → Rock Ridge → Joliet → ISO 9660 の生名**。
    ///
    /// UDF が頭なのは Windows がそう振る舞うから——UDF を持つ ISO では、ISO 9660 側に
    /// 何が書かれていても Windows は UDF の名前を出す（IMAPI2FS で `Fs=4/5/7` の 3 種を
    /// 作り `Mount-DiskImage` の列挙と突き合わせて実測）。UDF 名は Joliet の 64 文字上限も
    /// 受けない。**UDF だけを持つ ISO は、ここを通らないと開くことすらできない**
    /// ——`IsoImage::open` は LBA 16 に `CD001` を要求するが、UDF はそこに `BEA01` を置く。
    ///
    /// 続く 3 つは `hadris-iso` の `RootDirs::best_choice()` が持つ序列と同じだが、
    /// **条件をここに書き下す**——あちらの順位は公開されていない係数表
    /// （`EntryType::usefulness`）で決まるので、`Ord` に委ねると上流が係数を変えたときに
    /// 黙って別の名前空間へ移る。同じ理由で `hadris-optical` の `OpenPolicy::PreferUdf`
    /// にも乗らない。
    ///
    /// Rock Ridge を Joliet より上に置くのは、NM が全エントリに入るのが普通で、
    /// Joliet の 64 文字上限も受けないため（両方持つ ISO で実測）。
    fn open(archive_path: &Path, cancel: Option<&'a AtomicBool>) -> Result<Self, AppError> {
        // `archive_path` を [`ArchiveSource`] 経由で開く（#2088）。NAS 上の一過性ネットワーク
        // エラーは `ArchiveSource` が自動的に開き直して再開する。UDF と ISO 9660 の両方の
        // 試行がこの 1 回の open に乗る（[`SharedSource`]）。
        let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
        let failure = source.failure();
        Self::open_with(source, failure)
    }

    /// 読み口から開く（`open` の実体。読み口を差し替えたテストから呼べるよう分けてある）。
    ///
    /// **読み口の記録は先に見る**（#2088）。`UdfVolume::open` / `IsoImage::open` /
    /// 名前空間の選択はどれも読み口を読む。そこで再開を使い切った失敗を、UDF 側は
    /// 「UDF でない」と見なして ISO 9660 へ落ち、ISO 9660 側は文字列に潰して「壊れている」に
    /// する——どちらも環境側の失敗を別の答えに化けさせる。
    fn open_with(source: impl ReadSeek + 'a, failure: SourceFailure) -> Result<Self, AppError> {
        let mut source = SharedSource::new(source);

        // UDF として開けなかったら黙って ISO 9660 へ落ちる。UDF を持たない ISO が
        // 大半で、そこでの失敗は「無い」という答えそのものだから——`parse_vrs` は
        // LBA 16 から 16 セクターしか走査しないので空振りは安い。ボリューム認識
        // シーケンスはあるが構造が壊れている ISO も、ISO 9660 側が読めるなら読む。
        // **読み口の失敗だけは落とさない**——「無い」ではなく「読めなかった」だから。
        match udf::UdfView::open_with(source.clone(), failure.clone()) {
            Ok(view) => return Ok(IsoView::Udf(view)),
            Err(AppError::Io(e)) => return Err(AppError::Io(e)),
            Err(_) => {}
        }

        source.seek(SeekFrom::Start(0)).map_err(AppError::Io)?;
        let image = IsoImage::open(source).map_err(|e| {
            failure_or_io(&failure, e, |e| {
                AppError::ArchiveError(e.to_string().into())
            })
        })?;
        let namespace = IsoNamespace::select(&image);
        // 名前空間の選択（SVD の走査）は読めなくなったら打ち切って生名へ倒れる。
        // それが読み口の失敗なら、別の名前空間で黙って開かずに落とす。
        if let Some(io) = failure.take() {
            return Err(AppError::Io(io));
        }
        Ok(IsoView::Iso9660 {
            image,
            namespace,
            failure,
        })
    }

    /// ルートディレクトリ。
    fn root(&self) -> DirRef {
        match self {
            IsoView::Udf(view) => DirRef::Udf(view.root()),
            IsoView::Iso9660 { namespace, .. } => DirRef::Iso9660(namespace.root),
        }
    }

    /// ディレクトリ直下のエントリを、イメージ上の記録順のまま返す。
    ///
    /// 読めなかった 1 件は飛ばす（ISO 9660 側は元からそうしている）。ディレクトリ自体を
    /// 開けなければ `Err`。
    fn read_dir(&self, dir: DirRef) -> Result<Vec<ViewEntry>, AppError> {
        match (self, dir) {
            (IsoView::Udf(view), DirRef::Udf(icb)) => Ok(view
                .read_dir(&icb)?
                .into_iter()
                .map(|entry| ViewEntry {
                    name: entry.name,
                    is_dir: entry.is_dir,
                    size: entry.size,
                    last_modified: entry.last_modified,
                    body: EntryBody::Udf(entry.icb),
                })
                .collect()),
            (
                IsoView::Iso9660 {
                    image,
                    namespace,
                    failure,
                },
                DirRef::Iso9660(dir_ref),
            ) => {
                let mut entries = Vec::new();
                for item in image.open_dir(dir_ref).entries() {
                    let item = match item {
                        Ok(item) => item,
                        // 壊れたレコード 1 件で一覧を出せなくしない（従来どおり飛ばす）が、
                        // **読み口の失敗は飛ばさない**（#2088）——飛ばすと NAS の瞬断が
                        // 「不完全な一覧」に化ける。
                        Err(_) => {
                            skip_or_io(failure)?;
                            continue;
                        }
                    };
                    if item.is_special() {
                        continue;
                    }
                    entries.push(ViewEntry {
                        name: namespace.display_name(&item),
                        is_dir: item.is_directory(),
                        size: item.total_size(),
                        last_modified: entry_last_modified(&item),
                        body: EntryBody::Iso9660(Box::new(item)),
                    });
                }
                Ok(entries)
            }
            // `DirRef` は必ずそれを返した `IsoView` へ渡される（この型の外へ出さない）。
            _ => Err(AppError::ArchiveError(
                "iso: namespace and directory reference do not match".into(),
            )),
        }
    }

    /// ディレクトリのエントリを、その中へ降りるための参照にする。
    ///
    /// ファイルには `None` を返す。UDF ではディレクトリもファイルも同じ ICB で指されるので、
    /// ここで切らないと**ファイルを開ける「ディレクトリ」として答えてしまう**
    /// （ISO 9660 側は `as_dir_ref` 自身が弾く）。呼び出し側の `is_dir` 判定を当てにしない。
    ///
    /// `Ok(None)` は「降りられない」（ファイル・壊れたレコード）。ISO 9660 側は Rock Ridge の
    /// CL（再配置ディレクトリ）があると `DirEntry::as_dir_ref` がイメージを読むので、
    /// そこで読み口が再開を使い切った失敗だけは `Err(Io)` で伝える（#2088 セルフレビュー）。
    fn as_dir_ref(&self, entry: &ViewEntry) -> Result<Option<DirRef>, AppError> {
        if !entry.is_dir {
            return Ok(None);
        }
        match (self, &entry.body) {
            (_, EntryBody::Udf(icb)) => Ok(Some(DirRef::Udf(*icb))),
            (IsoView::Iso9660 { image, failure, .. }, EntryBody::Iso9660(item)) => {
                match item.as_dir_ref(image) {
                    Ok(dir) => Ok(Some(DirRef::Iso9660(dir))),
                    Err(_) => skip_or_io(failure).map(|()| None),
                }
            }
            _ => Ok(None),
        }
    }

    /// エントリ内容を読む。`limit` が `Some` なら先頭 `limit` バイトまで。
    fn read_entry(&self, entry: &ViewEntry, limit: Option<u64>) -> Result<Vec<u8>, AppError> {
        match (self, &entry.body) {
            (IsoView::Udf(view), EntryBody::Udf(icb)) => view.read_file(icb, limit),
            (IsoView::Iso9660 { image, failure, .. }, EntryBody::Iso9660(item)) => match limit {
                None => image.read_file(item).map_err(|e| {
                    failure_or_io(failure, e, |e| AppError::ArchiveError(e.to_string().into()))
                }),
                Some(limit) => read_entry_prefix(image, item, limit, failure),
            },
            _ => Err(AppError::ArchiveError(
                "iso: namespace and entry do not match".into(),
            )),
        }
    }
}

impl IsoNamespace {
    /// ISO 9660 系のうちどれを読むかを決める。順序の根拠は [`IsoView::open`] にある。
    fn select(image: &IsoImage<SharedSource<'_>>) -> Self {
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
/// `hadris-iso` 2.1 の検出は `JolietLevel::escape_sequence()`——32 バイトを**スペース埋め**で
/// 返していた——と生の 32 バイトを丸ごと比較した。ところが実際の ISO は同じ欄を **NUL 埋め**で
/// 書く（Windows の IMAPI2FS 製で実測: `25 2f 45 00 00 …`）。よって一致せず、Joliet は
/// 常に見落とされた（#1842）。2.5 で書き出しは NUL 埋めに、検出は先頭 3 バイトの比較に
/// 直ったが、埋め方に依らない判定をクレートの版に預けないよう、ここでは引き続き
/// 先頭 3 バイトだけを見る `JolietLevel::from_escape_sequence()` で自前に探す。
///
/// 複数の SVD があれば水準の高いほうを採る。
fn find_joliet_root(image: &IsoImage<SharedSource<'_>>) -> Option<DirectoryRef> {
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
///
/// `visited` には既に降りたディレクトリの同一性を入れる。**ディレクトリの指し先は
/// どちらの名前空間でもイメージ内の位置でしかない**ので、自分の祖先を指すイメージを
/// 作れば素朴な再帰は戻ってこない（UDF の ICB はとくに作りやすい）。
///
/// 止めるのは祖先に戻ったときだけでなく、**2 度目に見たディレクトリすべて**。UDF の
/// ディレクトリは親を 1 つしか持てない（`..` の FID は 1 本のポインター）ので、同じ
/// ディレクトリを 2 度見たらそのイメージは壊れている。祖先だけを見る形にすると、
/// 同じディレクトリを何度も指す細工で経路数が指数的に増える。
///
/// 読めないディレクトリは飛ばす（壊れたディレクトリ 1 つで一覧を出せなくしない）が、
/// **読み口の失敗（`AppError::Io`）は飛ばさず伝える**（#2088）——飛ばすと NAS の瞬断が
/// 「不完全な一覧」に化ける。
fn collect_entries_recursive(
    entries: &mut Vec<ArchiveEntry>,
    view: &IsoView<'_>,
    dir: DirRef,
    parent_path: &str,
    visited: &mut HashSet<u64>,
) -> Result<(), AppError> {
    let items = match view.read_dir(dir) {
        Ok(items) => items,
        Err(AppError::Io(e)) => return Err(AppError::Io(e)),
        Err(_) => return Ok(()),
    };
    for item in items {
        let path = if parent_path.is_empty() {
            item.name.clone()
        } else {
            format!("{}/{}", parent_path, item.name)
        };

        if item.is_dir {
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: true,
                size: 0,
                compressed_size: 0,
                last_modified: item.last_modified,
            });
            if let Some(sub) = view.as_dir_ref(&item)?
                && visited.insert(sub.id())
            {
                collect_entries_recursive(entries, view, sub, &path, visited)?;
            }
        } else {
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: false,
                size: item.size,
                compressed_size: item.size,
                last_modified: item.last_modified,
            });
        }
    }
    Ok(())
}

/// 開いたイメージの全エントリ（`list_entries` の実体）。読み口を差し替えたテストから呼べるよう、
/// 開く処理とは分けてある。
fn entries_of(view: &IsoView<'_>) -> Result<Vec<ArchiveEntry>, AppError> {
    let root = view.root();
    let mut entries = Vec::new();
    let mut visited = HashSet::from([root.id()]);
    collect_entries_recursive(&mut entries, view, root, "", &mut visited)?;
    Ok(entries)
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
/// 見つからない場合は `Ok(None)` を返す。
///
/// 途中のディレクトリが壊れていて読めないのも「見つからない」だが、**読み口の失敗
/// （`AppError::Io`）だけは伝える**（#2088 セルフレビュー）——潰すと NAS の瞬断が
/// 「Directory not found」「Entry not found」に化ける。
fn open_dir_at(view: &IsoView<'_>, internal_path: &str) -> Result<Option<DirRef>, AppError> {
    let mut current = view.root();
    for component in path_components(internal_path) {
        let items = match view.read_dir(current) {
            Ok(items) => items,
            Err(AppError::Io(e)) => return Err(AppError::Io(e)),
            Err(_) => return Ok(None),
        };
        let Some(found) = items
            .iter()
            .find(|item| item.is_dir && item.name.eq_ignore_ascii_case(component))
        else {
            return Ok(None);
        };
        let Some(next) = view.as_dir_ref(found)? else {
            return Ok(None);
        };
        current = next;
    }
    Ok(Some(current))
}

/// 内部パスを「親ディレクトリ」と「末尾の名前」に割る。ルート直下なら親は空。
fn split_parent(path_str: &str) -> Option<(&str, &str)> {
    let components = path_components(path_str);
    let target = *components.last()?;
    match path_str.rfind('/') {
        Some(idx) if components.len() > 1 => Some((&path_str[..idx], target)),
        _ => Some(("", target)),
    }
}

/// 内部パスの表記を揃える（区切りを `/` に、前後の `/` を落とす）。
fn normalize_internal_path(internal_path: &Path) -> String {
    internal_path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string()
}

impl ArchiveProvider for IsoArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["iso"]
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        entries_of(&IsoView::open(archive_path, cancel)?)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let path_str = normalize_internal_path(internal_path);

        let view = IsoView::open(archive_path, cancel)?;
        let dir = open_dir_at(&view, &path_str)?.ok_or_else(|| {
            AppError::ArchiveError(format!("Directory not found: {path_str}").into())
        })?;

        let parent_prefix = if path_str.is_empty() {
            String::new()
        } else {
            format!("{}/", path_str)
        };

        let mut seen = HashSet::new();
        let mut entries = Vec::new();

        for item in view.read_dir(dir)? {
            if !seen.insert(item.name.clone()) {
                continue;
            }
            entries.push(ArchiveEntry {
                path: format!("{}{}", parent_prefix, item.name),
                name: item.name,
                is_dir: item.is_dir,
                size: if item.is_dir { 0 } else { item.size },
                compressed_size: if item.is_dir { 0 } else { item.size },
                last_modified: item.last_modified,
            });
        }

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let path_str = normalize_internal_path(entry_path);
        if path_str.is_empty() {
            return Ok(true);
        }

        let view = IsoView::open(archive_path, cancel)?;
        let Some((parent_path, target_name)) = split_parent(&path_str) else {
            return Ok(false);
        };
        let Some(dir) = open_dir_at(&view, parent_path)? else {
            return Ok(false);
        };
        let items = view.read_dir(dir)?;

        Ok(items
            .iter()
            .any(|item| item.name.eq_ignore_ascii_case(target_name)))
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, None, cancel)
    }

    /// ISO は非圧縮なので展開比による増幅は無いが、申告サイズぶんのバッファを**読む前に
    /// 確保する**経路がある（ISO 9660 側の `read_file()` は `vec![0u8; total_size()]`）。
    /// 嘘の `data_len` / `information_length` で巨大な確保を起こせるため、`limit` を
    /// 超える分は確保も読み取りもしない（#1091）。どちらの名前空間でも extent を辿って
    /// 必要なぶんだけ範囲読みする。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, Some(limit), cancel)
    }
}

/// エントリ内容を読む。`limit` が `Some` なら先頭 `limit` バイトまで。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let path_str = normalize_internal_path(entry_path);
    let not_found =
        || AppError::ArchiveError(format!("Entry not found: {path_str}").into()) as AppError;

    let view = IsoView::open(archive_path, cancel)?;
    let (parent_path, target_name) = split_parent(&path_str).ok_or_else(not_found)?;
    let dir = open_dir_at(&view, parent_path)?.ok_or_else(not_found)?;

    let items = view.read_dir(dir)?;
    let entry = items
        .iter()
        .find(|item| !item.is_dir && item.name.eq_ignore_ascii_case(target_name))
        .ok_or_else(not_found)?;

    view.read_entry(entry, limit)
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

/// エントリの先頭 `limit` バイトまでを extent を辿って読む（ISO 9660 側）。
///
/// 確保するのは `min(申告サイズ, limit)` ぶんだけなので、`data_len` が嘘でも過大な確保に
/// ならない（多重 extent のファイルにも対応する）。
///
/// **読み口の記録は先に見る**（#2088）。`hadris-iso` 2.x は元の `io::Error` を保持しない
/// （`Error::erase`）ので、[`iso_io_error`] で戻しても raw os error は消えている。読み口が
/// 記録していれば、そちらの原因（os error 59 など）をそのまま返す。
fn read_entry_prefix(
    image: &IsoImage<SharedSource<'_>>,
    entry: &DirEntry,
    limit: u64,
    failure: &SourceFailure,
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
            .map_err(|e| failure_or_io(failure, e, |e| AppError::Io(iso_io_error(e))))?;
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
    use std::fs::File;

    /// `tests/fixtures/` に置いた ISO のパス。
    fn fixture(name: &str) -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures");
        path.push(name);
        path
    }

    fn fixture_path() -> std::path::PathBuf {
        fixture("test.iso")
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
        let entries = IsoArchiveProvider
            .list_entries(&fixture_path(), None)
            .unwrap();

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
            .list_directory(&fixture_path(), Path::new(""), None)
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
            .list_directory(&iso_path, Path::new(SUBDIR), None)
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
            .list_directory(&iso_path, Path::new(&SUBDIR.to_lowercase()), None)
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
                .list_directory(&iso_path, Path::new("NO_SUCH_DIR"), None)
                .is_err(),
            "存在しないディレクトリの列挙はエラーにすべき"
        );
    }

    #[test]
    fn test_iso_exists_root() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        assert!(provider.exists(&iso_path, Path::new(""), None).unwrap());
    }

    #[test]
    fn test_iso_exists_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        // ルート直下のファイル・ディレクトリ・その配下のファイルをそれぞれ明示的に見る。
        for path in [ROOT_FILE, SUBDIR, INNER_PATH] {
            assert!(
                provider.exists(&iso_path, Path::new(path), None).unwrap(),
                "{path} はフィクスチャに存在する"
            );
        }

        assert!(
            !provider
                .exists(&iso_path, Path::new(MISSING), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&iso_path, Path::new(&format!("{SUBDIR}/{MISSING}")), None)
                .unwrap(),
            "親ディレクトリが存在しても、その配下に無い名前は存在しない"
        );
        assert!(
            !provider
                .exists(
                    &iso_path,
                    Path::new(&format!("{MISSING}/{INNER_FILE}")),
                    None
                )
                .unwrap(),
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
        let entries = provider.list_entries(&iso_path, None).unwrap();
        let file_entry = entries
            .iter()
            .find(|e| !e.is_dir && e.size > 4)
            .expect("fixture should contain a file entry");

        let whole = provider
            .read_entry(&iso_path, Path::new(&file_entry.path), None)
            .expect("read_entry");
        let prefix = provider
            .read_entry_bounded(&iso_path, Path::new(&file_entry.path), 4, None)
            .expect("read_entry_bounded");

        assert_eq!(prefix.len(), 4);
        assert_eq!(prefix, whole[..4]);

        // 上限がエントリ全体より大きければ切り詰めない。
        let all = provider
            .read_entry_bounded(&iso_path, Path::new(&file_entry.path), 1 << 20, None)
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
                .read_entry(&iso_path, Path::new(ROOT_FILE), None)
                .unwrap(),
            ROOT_FILE_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(&iso_path, Path::new(INNER_PATH), None)
                .unwrap(),
            INNER_CONTENT
        );

        assert!(
            provider
                .read_entry(&iso_path, Path::new(MISSING), None)
                .is_err(),
            "存在しないエントリの読み取りはエラーにすべき"
        );
        assert!(
            provider
                .read_entry(&iso_path, Path::new(SUBDIR), None)
                .is_err(),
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

    /// SVD のエスケープシーケンス欄の埋めを `from` から `to` へ書き換え、書き換えた数を返す。
    ///
    /// `hadris-iso` 2.5 の書き出しは実 ISO（Windows の IMAPI2FS 製を生バイトで測ると
    /// `25 2f 45 00 00 …`）と同じ NUL 埋め（2.1 まではスペース埋めだった、#2767）。
    /// スペース埋めの対照を作るのはここだけ。`from == to` なら書き換えずに埋めを確かめる。
    fn repad_escape_sequences(image: &mut [u8], from: u8, to: u8) -> usize {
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
                    // 埋めが想定と違えば、この書き換えは対照を作れていない
                    // ——上流が書き出しを変えたら 2 つの ISO が同じ物になり、
                    // 片方の埋め方の検査が黙って消える（2.1→2.5 で実際に変わった）。
                    assert!(
                        image[field + 3..field + 32].iter().all(|b| *b == from),
                        "エスケープシーケンス欄が {from:#04x} 埋めで書かれていない"
                    );
                    // 先頭 3 バイト（`%/E` など）はそのまま、残りの埋めだけを替える。
                    image[field + 3..field + 32].fill(to);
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
            summarize(
                &provider
                    .list_directory(iso_path, Path::new(""), None)
                    .unwrap()
            ),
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
                    .list_directory(iso_path, Path::new(JOLIET_DIR), None)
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
        let mut flat = provider.list_entries(iso_path, None).unwrap();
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

        assert!(
            provider
                .exists(iso_path, Path::new(JOLIET_LONG), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(iso_path, Path::new(JOLIET_JA), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(iso_path, Path::new(&inner_path), None)
                .unwrap()
        );

        assert_eq!(
            provider
                .read_entry(iso_path, Path::new(JOLIET_JA), None)
                .unwrap(),
            JOLIET_JA_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(iso_path, Path::new(&inner_path), None)
                .unwrap(),
            JOLIET_INNER_CONTENT
        );
    }

    /// 実 ISO の形——エスケープシーケンス欄が NUL 埋め——でも Joliet を使う（#1842）。
    ///
    /// `hadris-iso` 2.1 の検出は 32 バイトを丸ごと比較したので、ここは常に見落とされた。
    /// 自前で SVD を拾わないと、名前は 8.3 に化けて非 ASCII は復元不能になる。
    #[test]
    fn joliet_is_used_when_the_escape_field_is_nul_padded() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = build_iso(joliet_input_files(), false);
        assert_eq!(
            repad_escape_sequences(&mut bytes, 0, 0),
            1,
            "NUL 埋めの SVD がちょうど 1 つ無いと、この検査は実 ISO の形を見ていない"
        );
        let iso_path = write_iso(&dir, "nul_padded.iso", &bytes);

        assert_joliet_view(&iso_path);
    }

    /// エスケープシーケンス欄がスペース埋めなら `hadris-iso` 2.1 でも Joliet を検出できたが、
    /// 名前は UCS-2BE なので `from_utf8_lossy` では読めない（#1842 の 2 層目）。
    ///
    /// 埋め方が違うだけで見える姿は同じでなければならない。
    #[test]
    fn joliet_names_are_decoded_when_the_crate_detects_the_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = build_iso(joliet_input_files(), false);
        assert_eq!(
            repad_escape_sequences(&mut bytes, 0, b' '),
            1,
            "書き換える SVD がちょうど 1 つ無いと、この検査は NUL 埋めの ISO を見ている"
        );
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
                    .list_directory(&iso_path, Path::new(""), None)
                    .unwrap()
            ),
            vec![(RRIP_LONG, RRIP_LONG, false, size, size)]
        );
        assert_eq!(
            IsoArchiveProvider
                .read_entry(&iso_path, Path::new(RRIP_LONG), None)
                .unwrap(),
            RRIP_LONG_CONTENT
        );
    }
    // --- UDF 名前空間（#1856） ---
    //
    // フィクスチャは**リポジトリに置いた実物**——Windows の IMAPI2FS が作った
    // `Fs=4`（UDF のみ）と `Fs=5`（ISO 9660 + UDF）。上の Joliet 側のようにその場で
    // 書き出さないのは、**読む側と同じ系統のコードで書くと自己整合してしまう**ため
    // （実際のイメージとの綴りの割れが原理的に出ない）。1 本 1.1 MB あるがほとんどが 0 なので、
    // git のオブジェクトは 2 本あわせて 8 KB 弱に収まる（実測 5,217 + 2,083 バイト）。
    //
    // 生成手順（`FileSystemsToCreate` だけを変えて 2 本作る）:
    //
    //   $fsi = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
    //   $fsi.FileSystemsToCreate = 4          # udf_only.iso / 5 なら udf_iso9660.iso
    //   $fsi.VolumeName = "TESTVOL"
    //   $fsi.Root.AddTree($src, $false)
    //   # $fsi.CreateResultImage().ImageStream を IStream::CopyTo でファイルへ落とす
    //
    // 元ツリーの更新日時は 2026-08-24T12:34:56Z に揃えてある（UDF は UTC で記録される）。

    /// 8.3 に落ちると復元できない長さの名前。
    const UDF_LONG: &str = "Long File Name With Spaces.txt";
    const UDF_LONG_CONTENT: &[u8] = b"long ascii";
    /// 8.3 では `______~1.TXT` に潰れる名前。
    const UDF_JA: &str = "日本語ファイル名.txt";
    const UDF_JA_CONTENT: &[u8] = b"japanese";
    /// 8.3 のままでも壊れない名前。復号が短い名前を傷つけないことの対照。
    const UDF_PLAIN: &str = "SHORT.TXT";
    const UDF_PLAIN_CONTENT: &[u8] = b"short";
    /// **BMP の外**にある文字を含む名前。CS0 の UTF-16 をコードユニット単位で
    /// `char` へ変換する実装（`hadris_udf::dir::decode_filename`）だと
    /// `emoji-.txt` に化ける。UDF を読むだけでは足りないことの観測点。
    const UDF_EMOJI: &str = "emoji-😀.txt";
    const UDF_EMOJI_CONTENT: &[u8] = b"emoji";
    const UDF_DIR: &str = "Sub Folder With Long Name";
    const UDF_INNER: &str = "Inner Long Name.txt";
    const UDF_INNER_CONTENT: &[u8] = b"inner";

    fn udf_inner_path() -> String {
        format!("{UDF_DIR}/{UDF_INNER}")
    }

    /// フィクスチャの元ツリーに与えた更新日時。UDF は type = 0（UTC）で記録する。
    fn udf_fixture_mtime() -> SystemTime {
        use chrono::TimeZone;
        SystemTime::from(
            chrono::Utc
                .with_ymd_and_hms(2026, 8, 24, 12, 34, 56)
                .single()
                .expect("固定した日時は一意"),
        )
    }

    /// ISO 9660 の生名をそのまま拾う。**2 つの名前空間が別の答えを返すこと**を
    /// 確かめるためだけに使う——同じ答えなら優先順を入れ替える変異が素通りする。
    fn iso9660_raw_names(iso_path: &Path) -> Vec<String> {
        let image = IsoImage::open(File::open(iso_path).expect("フィクスチャを開ける"))
            .expect("ISO 9660 としても開ける");
        let root = image.root_dir().dir_ref();
        image
            .open_dir(root)
            .entries()
            .filter_map(|entry| entry.ok())
            .filter(|entry| !entry.is_special())
            .map(|entry| String::from_utf8_lossy(entry.record.name()).into_owned())
            .collect()
    }

    /// UDF の名前空間が使われているときに見えるべき姿。
    ///
    /// 一覧・下位ディレクトリ・存在確認・読み取りの 4 経路すべてを通す——**どれか 1 つが
    /// 別の名前空間を見ていると、一覧に出た名前で開けないという形で壊れる**ため。
    fn assert_udf_view(iso_path: &Path) {
        let provider = IsoArchiveProvider;
        let inner_path = udf_inner_path();
        let long_size = UDF_LONG_CONTENT.len() as u64;
        let ja_size = UDF_JA_CONTENT.len() as u64;
        let plain_size = UDF_PLAIN_CONTENT.len() as u64;
        let emoji_size = UDF_EMOJI_CONTENT.len() as u64;
        let inner_size = UDF_INNER_CONTENT.len() as u64;

        // ルート直下はディレクトリが先、その中で名前順。
        assert_eq!(
            summarize(
                &provider
                    .list_directory(iso_path, Path::new(""), None)
                    .unwrap()
            ),
            vec![
                (UDF_DIR, UDF_DIR, true, 0, 0),
                (UDF_LONG, UDF_LONG, false, long_size, long_size),
                (UDF_PLAIN, UDF_PLAIN, false, plain_size, plain_size),
                (UDF_EMOJI, UDF_EMOJI, false, emoji_size, emoji_size),
                (UDF_JA, UDF_JA, false, ja_size, ja_size),
            ]
        );

        assert_eq!(
            summarize(
                &provider
                    .list_directory(iso_path, Path::new(UDF_DIR), None)
                    .unwrap()
            ),
            vec![(
                UDF_INNER,
                inner_path.as_str(),
                false,
                inner_size,
                inner_size
            )]
        );

        // フラット列挙はレコード順のままなので、並べ替えてから突き合わせる
        // （順序は書き出し側の都合で、こちらの契約ではない）。
        let mut flat = provider.list_entries(iso_path, None).unwrap();
        flat.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            summarize(&flat),
            vec![
                (UDF_LONG, UDF_LONG, false, long_size, long_size),
                (UDF_PLAIN, UDF_PLAIN, false, plain_size, plain_size),
                (UDF_DIR, UDF_DIR, true, 0, 0),
                (
                    inner_path.as_str(),
                    inner_path.as_str(),
                    false,
                    inner_size,
                    inner_size
                ),
                (UDF_EMOJI, UDF_EMOJI, false, emoji_size, emoji_size),
                (UDF_JA, UDF_JA, false, ja_size, ja_size),
            ]
        );

        for path in [UDF_LONG, UDF_JA, UDF_EMOJI, UDF_DIR, inner_path.as_str()] {
            assert!(
                provider.exists(iso_path, Path::new(path), None).unwrap(),
                "{path} はフィクスチャに存在する"
            );
        }
        assert!(!provider.exists(iso_path, Path::new(MISSING), None).unwrap());

        for (path, content) in [
            (UDF_JA, UDF_JA_CONTENT),
            (UDF_EMOJI, UDF_EMOJI_CONTENT),
            (inner_path.as_str(), UDF_INNER_CONTENT),
        ] {
            assert_eq!(
                provider
                    .read_entry(iso_path, Path::new(path), None)
                    .unwrap(),
                content,
                "{path} の中身"
            );
        }

        assert!(
            provider
                .read_entry(iso_path, Path::new(UDF_DIR), None)
                .is_err(),
            "ディレクトリはファイルとして読めない"
        );
    }

    /// UDF だけを持つ ISO を開いて長い名前を出す（#1856 の症状 1）。
    ///
    /// この ISO は **ISO 9660 としては開けない**——`IsoImage::open` は LBA 16 に `CD001` を
    /// 要求するが、UDF のボリューム認識シーケンスはそこに `BEA01` を置く。つまり UDF を
    /// 読めなければ 8.3 に化けるのではなく、一覧そのものが出ない。
    #[test]
    fn udf_only_iso_is_listed_with_long_names() {
        let iso_path = fixture("udf_only.iso");

        assert!(
            IsoImage::open(File::open(&iso_path).unwrap()).is_err(),
            "ISO 9660 として開けてしまうなら、このフィクスチャは UDF 単独ではない"
        );

        assert_udf_view(&iso_path);
    }

    /// ISO 9660 と UDF の両方を持つ ISO では UDF を採る（#1856 の症状 2）。
    ///
    /// **先に 2 つの名前空間が別の答えを返すことを確かめる**——同じ答えを返す ISO では、
    /// 優先順を入れ替える変異が素通りする（#1842 で踏んだ穴と同じ形）。
    #[test]
    fn udf_wins_over_iso9660() {
        let iso_path = fixture("udf_iso9660.iso");

        let raw = iso9660_raw_names(&iso_path);
        assert!(
            raw.iter().any(|name| name.contains('~')),
            "ISO 9660 側が 8.3 に潰れていないと、2 つの名前空間を区別できない: {raw:?}"
        );
        assert!(
            !raw.iter().any(|name| name.starts_with(UDF_LONG)),
            "ISO 9660 側に長い名前があるなら、この検査は UDF を見たことの証明にならない: {raw:?}"
        );

        assert_udf_view(&iso_path);
    }

    /// 更新日時を ICB から読む。
    ///
    /// `hadris_udf` の `UdfDirEntry` は日時を持たないので、そこへ素直に乗ると
    /// **ISO 9660 + UDF の ISO では今まで出ていた日付が消える**。ディレクトリも含めて
    /// 全エントリに入ることを見る。
    #[test]
    fn udf_entries_carry_the_modification_time() {
        let expected = udf_fixture_mtime();
        for name in ["udf_only.iso", "udf_iso9660.iso"] {
            let entries = IsoArchiveProvider
                .list_entries(&fixture(name), None)
                .unwrap();
            assert!(!entries.is_empty());
            for entry in &entries {
                assert_eq!(
                    entry.last_modified,
                    Some(expected),
                    "{name} の {} に更新日時が乗っていない",
                    entry.path
                );
            }
        }
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ返す（#1091）。
    ///
    /// `hadris_udf` の `read_file` は全量を読むので、UDF 側でも割り当て記述子を辿って
    /// 必要なぶんだけ読む。
    #[test]
    fn udf_bounded_read_returns_only_the_prefix() {
        let iso_path = fixture("udf_only.iso");
        let provider = IsoArchiveProvider;
        let entry = Path::new(UDF_LONG);

        let whole = provider.read_entry(&iso_path, entry, None).unwrap();
        assert_eq!(whole, UDF_LONG_CONTENT);

        let prefix = provider
            .read_entry_bounded(&iso_path, entry, 4, None)
            .unwrap();
        assert_eq!(prefix.len(), 4);
        assert_eq!(prefix, whole[..4]);

        // 上限がエントリ全体より大きければ切り詰めない。
        assert_eq!(
            provider
                .read_entry_bounded(&iso_path, entry, 1 << 20, None)
                .unwrap(),
            whole
        );
    }

    /// `UDF_DIR` を指す FID の ICB を `block` へ書き換え、書き換えた数を返す。
    ///
    /// FID の可変長部（名前）は `38 + implementation_use_length` の位置から始まる。
    /// 名前のバイト列を探し、そこから逆に FID の先頭を当てる——タグ識別子・
    /// implementation use 長・名前の長さの 3 つが揃う位置は 1 つしかない。
    ///
    /// 名前は **CS0 圧縮 ID 16（UTF-16BE）**で探す。IMAPI2FS は ASCII だけの名前も 16 で
    /// 書く（このフィクスチャを生バイトで走査して確認。ID 8 の綴りは 1 件も無い）。
    fn repoint_subdir_icb(image: &mut [u8], block: u32) -> usize {
        const FID_BASE_SIZE: usize = 38;
        /// FID 先頭から ICB の `logical_block_num` までのバイト数
        /// （タグ 16 + 版数 2 + 特性 1 + 名前長 1 + ICB の `extent_length` 4）。
        const ICB_BLOCK_OFFSET: usize = 24;

        let mut needle = vec![16u8];
        for unit in UDF_DIR.encode_utf16() {
            needle.extend_from_slice(&unit.to_be_bytes());
        }
        let name_len = u8::try_from(needle.len()).unwrap();

        let mut patched = 0usize;
        for pos in 0..image.len().saturating_sub(needle.len()) {
            if &image[pos..pos + needle.len()] != needle.as_slice() {
                continue;
            }
            for impl_use in 0..=64usize {
                let Some(start) = pos.checked_sub(FID_BASE_SIZE + impl_use) else {
                    break;
                };
                let tag = u16::from_le_bytes([image[start], image[start + 1]]);
                let declared_impl_use =
                    u16::from_le_bytes([image[start + 36], image[start + 37]]) as usize;
                if tag != 257 || declared_impl_use != impl_use || image[start + 19] != name_len {
                    continue;
                }
                image[start + ICB_BLOCK_OFFSET..start + ICB_BLOCK_OFFSET + 4]
                    .copy_from_slice(&block.to_le_bytes());
                patched += 1;
                break;
            }
        }
        patched
    }

    /// ディレクトリが自分の祖先を指していても走査は止まる。
    ///
    /// **ディレクトリの指し先はイメージ内の位置でしかない**ので、UDF の ICB を書き換えれば
    /// 循環は簡単に作れる。素朴な再帰は戻ってこない（スタックを使い切ってプロセスごと
    /// 落ちる）ため、既に降りたディレクトリを覚えて 2 度目で止める。
    #[test]
    fn a_directory_cycle_does_not_recurse_forever() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = std::fs::read(fixture("udf_only.iso")).unwrap();

        // ルートの ICB は「そこへ戻ったら循環」という唯一の相手なので、決め打ちにせず
        // 実際に開いて引く。
        let root_block = match IsoView::open(&fixture("udf_only.iso"), None).expect("開ける") {
            IsoView::Udf(view) => view.root().logical_block_num,
            IsoView::Iso9660 { .. } => panic!("UDF として開けるフィクスチャのはず"),
        };
        assert_eq!(
            repoint_subdir_icb(&mut bytes, root_block),
            1,
            "書き換える FID がちょうど 1 つ無いと、この検査は循環していないイメージを見ている"
        );

        let iso_path = write_iso(&dir, "cycle.iso", &bytes);
        let entries = IsoArchiveProvider
            .list_entries(&iso_path, None)
            .expect("循環していても列挙は返る");

        // `UDF_DIR` はルート自身を指すようになったので、そこへは降りない。
        // ルート直下の 5 件だけが出て、`UDF_DIR/…` は 1 件も出ない。
        let mut paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            vec![UDF_LONG, UDF_PLAIN, UDF_DIR, UDF_EMOJI, UDF_JA]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
            "循環を辿り直している"
        );
    }

    /// UDF を持たない ISO は今までどおり ISO 9660 として読む。
    ///
    /// UDF の判定は「無い」という答えを返すのが常態なので、**空振りが安全側に倒れること**
    /// をここで固定する（`parse_vrs` は LBA 16 から 16 セクターしか走査しない）。
    #[test]
    fn plain_iso9660_is_unaffected_by_the_udf_probe() {
        let entries = IsoArchiveProvider
            .list_entries(&fixture_path(), None)
            .unwrap();
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec![SUBDIR, INNER_PATH, ROOT_FILE]
        );
    }

    // ── 読み口の記録（#2088）────────────────────────────────────────────────

    use crate::infrastructure::local_filesystem::archive_source::testing::{
        FailureScheduler, Script,
    };
    use std::time::Duration;
    use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

    const NET_ERR: i32 = ERROR_UNEXP_NET_ERR.0 as i32;

    /// フィクスチャのバイト列を読み口にする。返す `Script` は `with_opener` へ渡す前に
    /// `opens` / `scheduler()` を取れる。
    fn script_for(name: &str) -> Script {
        Script::new(std::fs::read(fixture(name)).unwrap())
    }

    /// `script` から `IsoView` を開く（本番の `IsoView::open` と同じ経路で読み口だけ差し替え）。
    fn open_view(script: Script) -> Result<IsoView<'static>, AppError> {
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        let failure = source.failure();
        IsoView::open_with(source, failure)
    }

    fn assert_io_59(err: &AppError) {
        assert!(
            matches!(err, AppError::Io(e) if e.raw_os_error() == Some(NET_ERR)),
            "Io(59) ではなく別の分類で戻った: {err:?}"
        );
    }

    /// 再開 3 回を使い切る回数（1 回の read で 4 回失敗させれば諦める）。
    fn exhaust(scheduler: &FailureScheduler) {
        for _ in 0..10 {
            scheduler.schedule_read_failure(0, NET_ERR);
        }
    }

    /// **開く途中で読み口が再開し切れなければ、「壊れている」ではなく `Io` で返る**（#2088）。
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io() {
        let script = script_for("test.iso");
        exhaust(&script.scheduler());
        let err = open_view(script).map(|_| ()).expect_err("開けないはず");
        assert_io_59(&err);
    }

    /// 一過性の失敗は開き直して再開し、普通に開ける。`opens == 2` で `ArchiveSource` を
    /// 通っていることを固定する。
    #[test]
    fn a_transient_source_failure_is_retried_while_opening() {
        let script = script_for("test.iso");
        script.schedule_read_failure(0, NET_ERR);
        let opens = script.opens.clone();
        let view = open_view(script).expect("再開して開ける");
        assert!(matches!(view, IsoView::Iso9660 { .. }));
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }

    /// **UDF と ISO 9660 の試行は 1 回の open に乗る**（#2088）。以前は UDF で開けなかった
    /// ときにもう 1 回ファイルを開いていた。
    #[test]
    fn an_iso_is_opened_once_for_both_namespace_attempts() {
        let script = script_for("test.iso");
        let opens = script.opens.clone();
        let view = open_view(script).expect("開ける");
        assert!(matches!(view, IsoView::Iso9660 { .. }));
        assert_eq!(
            opens.get(),
            1,
            "UDF の空振りのあと ISO 9660 のために開き直している"
        );
        assert_eq!(
            entries_of(&view)
                .unwrap()
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            vec![SUBDIR, INNER_PATH, ROOT_FILE],
            "共有した読み口を巻き戻さずに ISO 9660 を読んでいる"
        );
    }

    /// **UDF の試行で読み口が落ちたら、ISO 9660 へ黙って落ちない**（#2088）。落ちると
    /// UDF を持つ ISO が瞬断のときだけ別の名前空間（8.3 名）で開く。
    #[test]
    fn a_source_failure_during_the_udf_attempt_is_not_swallowed() {
        let script = script_for("udf_iso9660.iso");
        // ちょうど 4 回——UDF の試行の最初の read で再開を使い切り、そのあとの
        // ISO 9660 の試行には失敗が残らない（素通しなら ISO 9660 で開けてしまう）。
        for _ in 0..4 {
            script.schedule_read_failure(0, NET_ERR);
        }
        let err = match open_view(script) {
            Ok(IsoView::Iso9660 { .. }) => {
                panic!("読み口の失敗を「UDF でない」と見なして ISO 9660 で開いた")
            }
            Ok(IsoView::Udf(_)) => panic!("読み口が失敗しているのに UDF で開けた"),
            Err(e) => e,
        };
        assert_io_59(&err);
    }

    /// **走査の途中で読み口が再開し切れなければ、「読めない 1 件」として飛ばさず `Io` で返る**
    /// （#2088）。飛ばすと `Ok(空)`——瞬断が「空のディレクトリ」に化ける。
    #[test]
    fn a_source_failure_while_listing_a_directory_is_not_skipped() {
        let script = script_for("test.iso");
        let scheduler = script.scheduler();
        let view = open_view(script).expect("開ける");
        exhaust(&scheduler);

        let err = view
            .read_dir(view.root())
            .map(|items| items.len())
            .expect_err("読み口が失敗し続けているのに一覧が返った");
        assert_io_59(&err);
    }

    /// 同じことを `list_entries` の再帰でも——`collect_entries_recursive` は読めない
    /// ディレクトリを飛ばすが、読み口の失敗は伝える（#2088）。
    #[test]
    fn a_source_failure_while_collecting_entries_is_reported() {
        let script = script_for("test.iso");
        let scheduler = script.scheduler();
        let view = open_view(script).expect("開ける");
        exhaust(&scheduler);

        let err = entries_of(&view).expect_err("読み口が失敗し続けているのに一覧が返った");
        assert_io_59(&err);
    }

    /// **パスを降りる途中で読み口が再開し切れなければ、「見つからない」ではなく `Io` で返る**
    /// （#2088 セルフレビュー）。`list_directory` / `read_entry` が親まで降りる `open_dir_at` は
    /// 読めないディレクトリを `None` に潰していた。
    #[test]
    fn a_source_failure_while_descending_to_a_directory_is_reported() {
        let script = script_for("test.iso");
        let scheduler = script.scheduler();
        let view = open_view(script).expect("開ける");
        exhaust(&scheduler);

        let err = open_dir_at(&view, SUBDIR)
            .map(|dir| dir.is_some())
            .expect_err("読み口が失敗し続けているのに「見つからない」で返った");
        assert_io_59(&err);
    }

    /// **取り出しの途中で読み口が再開し切れなければ、raw os error を保ったまま `Io` で返る**
    /// （#2088）。全量（`read_file`）は `ArchiveError` に、先頭だけ（`read_bytes_at`）は
    /// `hadris-iso` が元の `io::Error` を保持しないので kind だけの `Io` に化けていた。
    #[test]
    fn a_source_failure_while_reading_an_entry_keeps_the_os_error() {
        for limit in [None, Some(4u64)] {
            let script = script_for("test.iso");
            let scheduler = script.scheduler();
            let view = open_view(script).expect("開ける");
            let items = view.read_dir(view.root()).expect("ルートは読める");
            let entry = items
                .iter()
                .find(|item| item.name == ROOT_FILE)
                .expect("フィクスチャのルートファイル");
            exhaust(&scheduler);

            let err = view
                .read_entry(entry, limit)
                .expect_err("読み口が失敗し続けているのに読めた");
            assert_io_59(&err);
        }
    }
}
