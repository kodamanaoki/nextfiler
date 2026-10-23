//! ISO イメージの中の UDF 名前空間（#1856）。
//!
//! `hadris-udf` に任せるのは**ボリュームを開くところまで**——ボリューム認識シーケンス
//! （VRS）から Anchor Volume Descriptor Pointer、ボリューム記述子列、File Set Descriptor
//! までの解決と、記述子の型・タグ検証・FID の切り出し。ディレクトリの走査と ICB の
//! 読み取りはここで持つ。
//!
//! **クレートの一覧（`UdfDir` / `read_file`）に乗らないのは 3 つの理由による。**
//!
//! 1. `UdfDirEntry` は更新日時を持たない。ISO 9660 側は日時を出しているので、そのまま
//!    乗ると `ISO 9660 + UDF` の ISO で日付列が消える。
//! 2. 先頭だけを読む口が無い（`read_file` は全量）。[`ArchiveProvider::read_entry_bounded`]
//!    の契約——「上限を超える分は展開しない」（#1091）——を満たせない。
//! 3. `hadris_udf::dir::decode_filename` は CS0 圧縮 ID 16（UTF-16BE）を 1 コードユニット
//!    ずつ `char::from_u32` に掛けるので、**サロゲートペアが黙って落ちる**
//!    （`emoji-😀.txt` が `emoji-.txt` になるのを実測）。生バイトは `UdfDirEntry` に
//!    残らないため、クレートの一覧に乗る限り外からは直せない。
//!
//! いずれも **ICB を自分で 1 回読めば同時に解ける**。クレート側の一覧は種別とサイズを埋める
//! ためだけに子の ICB を読み直すので（Known Limitations の「one extra seek per file」）、
//! 自前で走査すればその重複も無くなる——ただし**ルート直下だけは例外**で、[`UdfView::open_with`]
//! がルートの ICB を引くのに `root_dir()` を通るぶん二重に読む（理由と実測はそちら）。
//!
//! [`ArchiveProvider::read_entry_bounded`]: crate::domain::archive_provider::ArchiveProvider::read_entry_bounded

// `hadris-udf` のオンディスク構造体は `bytemuck::Pod` で、読み出した生バイトを
// そのまま数値として解釈する（クレート内部の `into_native` も `to_le()` = リトル
// エンディアンでの恒等変換に頼っている）。ビッグエンディアン環境では黙って別の値を
// 読むので、静かに壊れるより先にビルドを止める。NextFiler の対象は x86_64 と ARM64。
#[cfg(target_endian = "big")]
compile_error!("UDF のオンディスク構造体はリトルエンディアン前提で読んでいる");

use super::{SharedSource, skip_or_io};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::{SourceFailure, failure_or_io};
use hadris_udf::descriptor::{
    DescriptorTag, ExtentType, LongAllocationDescriptor, ShortAllocationDescriptor, TagIdentifier,
};
use hadris_udf::dir::{FileCharacteristics, FileIdentifierDescriptor};
use hadris_udf::file::{AllocationType, ExtendedFileEntry, FileEntry};
use hadris_udf::{SECTOR_SIZE, UdfTimestamp, UdfVolume};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::time::SystemTime;

/// エントリ 1 件を指す ICB。UDF ではディレクトリもファイルもこれで指され、
/// **同一性もこれが持つ**（走査で同じディレクトリへ戻ったかの判定に使う）。
pub(super) type IcbRef = LongAllocationDescriptor;

/// 走査で得たエントリ 1 件。
pub(super) struct UdfEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
    /// このエントリ自身の ICB。ディレクトリなら次の走査の入口、ファイルなら
    /// 読み取りの入口になる。
    pub icb: IcbRef,
}

/// 開いた UDF ボリューム。
pub(super) struct UdfView<'a> {
    /// `UdfVolume` から取り戻したイメージ本体。走査も読み取りもこの 1 本で行う
    /// （ISO 9660 の試行とも共有する読み口。#2088）。
    file: SharedSource<'a>,
    /// 読み口の失敗の記録。子の ICB を「読めない 1 件」と見なす前に見る（#2088）。
    failure: SourceFailure,
    /// パーティションの開始セクター。論理ブロック番号はここからの相対。
    partition_start: u32,
    /// ルートディレクトリの ICB。
    root: IcbRef,
    /// イメージの全長。**改竄された長さで確保しない**ための上界（#1091 と同じ趣旨）。
    image_len: u64,
}

impl<'a> UdfView<'a> {
    /// UDF として開く。UDF を持たない ISO では `Err` になる——`parse_vrs` が LBA 16 から
    /// 16 セクターだけを走査して `BEA01` / `NSR0x` / `TEA01` を探すので、空振りは安い。
    ///
    /// **読み口の記録は先に見る**（#2088）。`UdfVolume::open` / `root_dir` が読み口の失敗を
    /// 自分のエラーに包むと、呼び出し側（`IsoView::open_with`）はそれを「UDF でない」と
    /// 見なして ISO 9660 へ落ちてしまう。記録があれば `AppError::Io` で返す。
    pub(super) fn open_with(
        source: SharedSource<'a>,
        failure: SourceFailure,
    ) -> Result<Self, AppError> {
        let volume = UdfVolume::open(source).map_err(|e| {
            failure_or_io(&failure, e, |e| {
                AppError::ArchiveError(format!("udf: {e:?}").into())
            })
        })?;
        let partition_start = volume.info().partition_start;

        // ルートの ICB は File Set Descriptor にあるが、`UdfVolume` はそれを公開していない。
        // ECMA-167 4/14.4.3 で、ディレクトリの先頭 FID は親を指す `PARENT` エントリであり、
        // **ルートのそれはルート自身を指す**。ここだけクレートの一覧を借りて、その ICB を取る。
        //
        // この 1 回は**ルート直下の子 ICB を余分に読む**（クレートがサイズを埋めるため）。
        // ルート 500 件で 1.0〜1.3 ms、通常のルート（数件）で 11〜15 µs（実測）。避けるには
        // ボリューム記述子列の走査と partition map の解決を自前で持つことになり、そちらは
        // 手持ちのイメージでは確かめきれない分岐（複数パーティション）を抱える。**呼び出し
        // ごとにイメージを開き直す設計そのものが既に項目数に比例する**ので、ここは定数倍の
        // 増加に留まると見て、確かめられるほうを採った。
        let root = volume
            .root_dir()
            .map_err(|e| {
                failure_or_io(&failure, e, |e| {
                    AppError::ArchiveError(format!("udf root: {e:?}").into())
                })
            })?
            .all_entries()
            .find(|entry| entry.is_parent())
            .map(|entry| entry.icb)
            .ok_or_else(|| {
                // `all_entries` は読めない FID を黙って終端にするので、ここでも記録を先に見る。
                failure_or_io(&failure, (), |()| {
                    AppError::ArchiveError("udf root: the root directory has no parent FID".into())
                })
            })?;

        let mut file = volume.into_inner();
        let image_len = file.seek(SeekFrom::End(0)).map_err(AppError::Io)?;

        Ok(Self {
            file,
            failure,
            partition_start,
            root,
            image_len,
        })
    }

    /// ルートディレクトリ。
    pub(super) fn root(&self) -> IcbRef {
        self.root
    }

    /// ディレクトリ直下のエントリを、記録順のまま返す。
    ///
    /// `PARENT`（`..`）と `DELETED` の FID は落とす。名前は CS0 を[自前で復号](decode_cs0)する。
    pub(super) fn read_dir(&self, dir: &IcbRef) -> Result<Vec<UdfEntry>, AppError> {
        let icb = self.read_icb(dir)?;
        if !icb.is_dir {
            return Err(AppError::ArchiveError("udf: not a directory".into()));
        }
        // ディレクトリ本体は全量が要る。`information_length` は改竄されうるので、
        // 確保の上界はイメージ長で抑える（[`Self::read_bytes`] が行う）。
        let fid_data = self.read_bytes(&icb, icb.size)?;

        let mut entries = Vec::new();
        for (name, icb) in visible_fids(&fid_data) {
            // 種別・サイズ・更新日時は FID ではなく子の ICB にある。読めない 1 件で
            // ディレクトリごと落とさない——ISO 9660 側も壊れたレコードは飛ばす。
            // ただし**読み口の失敗は飛ばさない**（#2088）——飛ばすと NAS の瞬断が
            // 「不完全な一覧」に化ける。
            let child = match self.read_icb(&icb) {
                Ok(child) => child,
                Err(_) => {
                    skip_or_io(&self.failure)?;
                    continue;
                }
            };
            entries.push(UdfEntry {
                name,
                is_dir: child.is_dir,
                size: child.size,
                last_modified: child.last_modified,
                icb,
            });
        }
        Ok(entries)
    }

    /// エントリ内容を読む。`limit` が `Some` なら**先頭 `limit` バイトまでしか
    /// 確保も読み取りもしない**。
    pub(super) fn read_file(
        &self,
        entry_icb: &IcbRef,
        limit: Option<u64>,
    ) -> Result<Vec<u8>, AppError> {
        let icb = self.read_icb(entry_icb)?;
        if icb.is_dir {
            return Err(AppError::ArchiveError(
                "udf: a directory cannot be read as a file".into(),
            ));
        }
        self.read_bytes(&icb, limit.unwrap_or(icb.size))
    }

    /// ICB（File Entry / Extended File Entry）を 1 セクター読んで、必要な値を取り出す。
    fn read_icb(&self, icb: &IcbRef) -> Result<Icb, AppError> {
        let block = icb.logical_block_num;
        let sector = self.partition_start as u64 + block as u64;
        let mut buffer = vec![0u8; SECTOR_SIZE];
        self.read_exact_at(sector * SECTOR_SIZE as u64, &mut buffer)?;

        let tag = read_tag(&buffer);
        let identifier = tag.identifier();
        // `validate` の第 1 引数は「期待するタグ」。ICB として**受け入れる種類は 2 つ**
        // あるので、ここでは識別子そのものを渡して残りの検査（チェックサム・版・予約
        // バイト・記録位置）だけを効かせ、種類の判別は下の `match` で行う。
        tag.validate(identifier, block)
            .map_err(|e| AppError::ArchiveError(format!("udf icb: {e:?}").into()))?;
        // CRC も見る。クレートの `validate_bytes` が同じ順で行っているが、そちらは
        // `pub(crate)` なので届かない。
        if tag.descriptor_crc_length > 0 && !tag.verify_crc(&buffer[DescriptorTag::SIZE..]) {
            return Err(AppError::ArchiveError(
                "udf icb: descriptor CRC mismatch".into(),
            ));
        }

        let (size, is_dir, allocation_type, alloc_offset, alloc_length, modified) = match identifier
        {
            TagIdentifier::FileEntry => {
                let fe = bytemuck::pod_read_unaligned::<FileEntry>(&buffer[..FileEntry::BASE_SIZE]);
                (
                    fe.size(),
                    fe.is_directory(),
                    fe.allocation_type(),
                    FileEntry::BASE_SIZE + fe.extended_attributes_length as usize,
                    fe.allocation_descriptors_length as usize,
                    fe.modification_time,
                )
            }
            TagIdentifier::ExtendedFileEntry => {
                let fe = bytemuck::pod_read_unaligned::<ExtendedFileEntry>(
                    &buffer[..ExtendedFileEntry::BASE_SIZE],
                );
                (
                    fe.size(),
                    fe.is_directory(),
                    fe.allocation_type(),
                    ExtendedFileEntry::BASE_SIZE + fe.extended_attributes_length as usize,
                    fe.allocation_descriptors_length as usize,
                    fe.modification_time,
                )
            }
            other => {
                return Err(AppError::ArchiveError(
                    format!("udf icb: unexpected descriptor tag {other:?}").into(),
                ));
            }
        };

        // `extended_attributes_length` / `allocation_descriptors_length` はどちらも
        // オンディスクの u32 なので、壊れたイメージはセクターの外を指せる。
        let end = alloc_offset
            .checked_add(alloc_length)
            .filter(|end| *end <= buffer.len())
            .ok_or_else(|| {
                AppError::ArchiveError(
                    "udf icb: allocation descriptors point outside the sector".into(),
                )
            })?;

        Ok(Icb {
            is_dir,
            size,
            last_modified: timestamp_to_system_time(&modified),
            allocation_type,
            allocation: buffer[alloc_offset..end].to_vec(),
        })
    }

    /// ICB の割り当て記述子を辿って、先頭 `limit` バイトまでを読む。
    ///
    /// 確保の上限は `min(申告サイズ, limit, イメージ長)` で、`information_length` が嘘でも
    /// 過大な確保にならない（ISO 9660 側の `read_entry_prefix` と同じ考え方）。中身の
    /// 組み立ては [`gather_allocation`] が行う——I/O をこの 1 か所へ閉じ込めて、extent
    /// 種別の扱いをテストから直接見られるようにするため。
    fn read_bytes(&self, icb: &Icb, limit: u64) -> Result<Vec<u8>, AppError> {
        let wanted = icb.size.min(limit).min(self.image_len);
        let wanted = usize::try_from(wanted)
            .map_err(|_| AppError::ArchiveError("udf entry does not fit in memory".into()))?;
        let partition_start = self.partition_start;
        gather_allocation(
            &icb.allocation,
            icb.allocation_type,
            wanted,
            &mut |block, buffer| {
                self.read_exact_at(
                    (partition_start as u64 + block as u64) * SECTOR_SIZE as u64,
                    buffer,
                )
            },
        )
    }

    /// イメージの `at` から `buffer` を埋める。イメージの外へ出る要求は先に弾く
    /// ——`read_exact` に任せると、壊れたイメージでも確保だけは済んでしまう。
    fn read_exact_at(&self, at: u64, buffer: &mut [u8]) -> Result<(), AppError> {
        if at.saturating_add(buffer.len() as u64) > self.image_len {
            return Err(AppError::ArchiveError(
                "udf: read past the end of the image".into(),
            ));
        }
        // `SharedSource` は中で `RefCell` を持つ複製ハンドルなので、`&self` から読み口を取れる。
        let mut file = self.file.clone();
        file.seek(SeekFrom::Start(at)).map_err(AppError::Io)?;
        file.read_exact(buffer).map_err(AppError::Io)
    }
}

/// ICB から取り出した、走査と読み取りに要る値。
struct Icb {
    is_dir: bool,
    size: u64,
    last_modified: Option<SystemTime>,
    allocation_type: AllocationType,
    /// 割り当て記述子の並び（ICB セクターから切り出した写し）。
    allocation: Vec<u8>,
}

/// File Identifier Descriptor の並びから「一覧に載せる項目」を取り出す。
///
/// **I/O をしない**——落とすものをテストから直接見られるようにするため。落とすのは 3 種類:
///
/// - `PARENT`（`..`）。実イメージでは名前の長さが 0 だが、**名前が空かどうかで代用しない**
///   ——それだと親を落としているのが「親だから」ではなく「たまたま空だから」になる。
/// - `DELETED`。マスタリング済みのイメージには現れないが、パケットライトされた UDF には
///   残る。名前は普通に入っているので、ここで落とさないと消したはずの項目が一覧に出る。
/// - 名前を復号できなかったもの（未知の CS0 圧縮 ID）。表示にも照合にも使えない。
fn visible_fids(fid_data: &[u8]) -> Vec<(String, IcbRef)> {
    let mut entries = Vec::new();
    let mut offset = 0usize;
    while offset + FileIdentifierDescriptor::BASE_SIZE <= fid_data.len() {
        let Ok((fid, variable)) = FileIdentifierDescriptor::from_bytes(&fid_data[offset..]) else {
            // タグが壊れていたら、その先は並びとして信用できない。
            break;
        };
        offset += fid.total_size();

        let characteristics = FileCharacteristics::from_bits_truncate(fid.file_characteristics);
        if characteristics.intersects(FileCharacteristics::PARENT | FileCharacteristics::DELETED) {
            continue;
        }

        let name_start = fid.implementation_use_length as usize;
        let name_end = name_start + fid.file_identifier_length as usize;
        if name_end > variable.len() {
            continue;
        }
        let name = decode_cs0(&variable[name_start..name_end]);
        if name.is_empty() {
            continue;
        }
        entries.push((name, fid.icb));
    }
    entries
}

/// パーティション内の論理ブロックからバイト列を読む口。
///
/// [`gather_allocation`] が I/O に触れる**唯一の穴**で、テストではイメージの写しを返す
/// 閉包を渡す。Allocation Extent Descriptor を辿るには走査の途中で読みが要るので、
/// 「記述子を全部解いてから読む」の順には分けられない。
type BlockReader<'a> = dyn FnMut(u32, &mut [u8]) -> Result<(), AppError> + 'a;

/// 割り当て記述子の並びを辿って、先頭 `wanted` バイトまでを組み立てる。
///
/// **extent の種別**（`extent_length` の上位 2 bit・ECMA-167 4/14.14.1.1）で扱いが変わる。
/// `length()` はこの 2 bit を落とすだけなので、**長さだけを見て全部を「記録済みの中身」と
/// して読むと黙って別のバイト列を返す**:
///
/// - `RecordedAllocated` — その位置から読む。
/// - `AllocatedNotRecorded` / `NotAllocatedNotRecorded` — 記録されていないので中身はゼロ。
///   イメージ上のそのセクターには**前の内容が残っている**ことがあり、読むと別のファイルの
///   断片を返す。
/// - `NextExtent` — そこにあるのはファイルの中身ではなく Allocation Extent Descriptor
///   （タグ 258）と、その後ろに続く割り当て記述子。中身として読むと **AED 自体を返し、
///   しかも残りの extent を丸ごと落とす**（記述子が ICB に収まらない断片化ファイルは
///   この形になる）。
fn gather_allocation(
    descriptors: &[u8],
    kind: AllocationType,
    wanted: usize,
    read_block: &mut BlockReader<'_>,
) -> Result<Vec<u8>, AppError> {
    // **`wanted` ぶんを先に確保しない**。`wanted` はイメージ長で抑えてあるだけなので、
    // 大きなイメージの中に「巨大だと申告するだけで実体は数 KiB」のエントリを置かれると、
    // 読む前の確保だけが通ってしまう（#1091 と同じ形）。組み立てた分だけ伸ばす。
    let mut out = Vec::new();

    let step = match kind {
        // 中身が ICB セクターの中に直接入っている（小さなファイル・空ディレクトリ）。
        AllocationType::Embedded => {
            let take = descriptors.len().min(wanted);
            out.extend_from_slice(&descriptors[..take]);
            return Ok(out);
        }
        AllocationType::Short => SHORT_AD_SIZE,
        AllocationType::Long => LONG_AD_SIZE,
        AllocationType::Extended => {
            return Err(AppError::ArchiveError(
                "udf: extended allocation descriptors are not supported".into(),
            ));
        }
    };

    let mut current = descriptors.to_vec();
    // AED が自分自身や既に見たブロックを指す並びは、追い続けると戻ってこない。
    let mut seen_extents = HashSet::new();

    loop {
        let mut next: Option<(u32, u32)> = None;
        for chunk in current.chunks(step) {
            if out.len() >= wanted || chunk.len() < step {
                break;
            }
            let (length, block, extent_type) = decode_allocation_descriptor(chunk, step);
            if length == 0 {
                break;
            }
            match extent_type {
                ExtentType::RecordedAllocated => {
                    let take = (length as usize).min(wanted - out.len());
                    let at = out.len();
                    out.resize(at + take, 0);
                    read_block(block, &mut out[at..])?;
                }
                ExtentType::AllocatedNotRecorded | ExtentType::NotAllocatedNotRecorded => {
                    let take = (length as usize).min(wanted - out.len());
                    out.resize(out.len() + take, 0);
                }
                ExtentType::NextExtent => {
                    next = Some((block, length));
                    break;
                }
            }
        }

        let Some((block, length)) = next else { break };
        if !seen_extents.insert(block) {
            return Err(AppError::ArchiveError(
                "udf: allocation extent descriptors form a cycle".into(),
            ));
        }
        current = read_allocation_extent(block, length, read_block)?;
    }
    Ok(out)
}

/// 割り当て記述子 1 つから (長さ, 論理ブロック番号, extent 種別) を取り出す。
fn decode_allocation_descriptor(chunk: &[u8], step: usize) -> (u32, u32, ExtentType) {
    if step == SHORT_AD_SIZE {
        let ad = bytemuck::pod_read_unaligned::<ShortAllocationDescriptor>(chunk);
        (ad.length(), ad.extent_position, ad.extent_type())
    } else {
        let ad = bytemuck::pod_read_unaligned::<LongAllocationDescriptor>(chunk);
        (ad.length(), ad.logical_block_num, ad.extent_type())
    }
}

/// Allocation Extent Descriptor（ECMA-167 4/14.5）を読み、続きの割り当て記述子を返す。
///
/// 並びは AED のヘッダー（タグ 16 + 直前の AED の位置 4 + 記述子の長さ 4）の直後から始まる。
/// 長さは AED 自身の申告を使い、**`NextExtent` の extent 長でも上から抑える**——どちらも
/// オンディスクの値なので、片方だけを信じると確保が跳ねる。
///
/// **CRC は AED 全体を読んでから見る。** `DescriptorCRCLength` は UDF 2.60 §2.3.11.1 で
/// **8 または `8 + LengthOfAllocationDescriptors`** のどちらかで、後者が正規な AED でも
/// 普通に使われる。ヘッダーの 8 バイトだけを `verify_crc` へ渡すと、そちらは長さ不足を
/// 無条件に `false` で返すので、**有効な断片化ファイルを必ず拒否する**（PR#1865 の指摘）。
/// 長さがこの 2 つのどちらでもない AED は、CRC が任意の前半だけを覆う形になるので弾く。
fn read_allocation_extent(
    block: u32,
    extent_length: u32,
    read_block: &mut BlockReader<'_>,
) -> Result<Vec<u8>, AppError> {
    let mut header = [0u8; ALLOCATION_EXTENT_HEADER_SIZE];
    read_block(block, &mut header)?;

    let tag = read_tag(&header);
    tag.validate(TagIdentifier::AllocationExtentDescriptor, block)
        .map_err(|e| AppError::ArchiveError(format!("udf aed: {e:?}").into()))?;

    let declared = u32::from_le_bytes([header[20], header[21], header[22], header[23]]) as usize;
    let room = (extent_length as usize).saturating_sub(ALLOCATION_EXTENT_HEADER_SIZE);
    // 申告が自分の extent に収まらない AED は壊れている。黙って切り詰めると、CRC の
    // 対象範囲も申告と食い違って「壊れているのに通る／正しいのに落ちる」が混ざる。
    if declared > room {
        return Err(AppError::ArchiveError(
            "udf aed: allocation descriptors do not fit the extent".into(),
        ));
    }
    if declared > MAX_ALLOCATION_EXTENT_BYTES {
        return Err(AppError::ArchiveError(
            "udf aed: allocation descriptor area is implausibly large".into(),
        ));
    }

    let mut area = vec![0u8; ALLOCATION_EXTENT_HEADER_SIZE + declared];
    read_block(block, &mut area)?;

    let crc_length = tag.descriptor_crc_length as usize;
    if crc_length != ALLOCATION_EXTENT_PAYLOAD_SIZE
        && crc_length != ALLOCATION_EXTENT_PAYLOAD_SIZE + declared
    {
        return Err(AppError::ArchiveError(
            "udf aed: unexpected descriptor CRC length".into(),
        ));
    }
    if !tag.verify_crc(&area[DescriptorTag::SIZE..]) {
        return Err(AppError::ArchiveError(
            "udf aed: descriptor CRC mismatch".into(),
        ));
    }

    area.drain(..ALLOCATION_EXTENT_HEADER_SIZE);
    Ok(area)
}

/// Allocation Extent Descriptor のヘッダー長（タグ 16 + 直前の位置 4 + 記述子長 4）。
const ALLOCATION_EXTENT_HEADER_SIZE: usize = 24;

/// AED のうちタグを除いた部分の長さ（直前の位置 4 + 記述子長 4）。
/// `DescriptorCRCLength` が取りうる 2 つの値の基になる。
const ALLOCATION_EXTENT_PAYLOAD_SIZE: usize = ALLOCATION_EXTENT_HEADER_SIZE - DescriptorTag::SIZE;

/// 1 つの AED が抱えられる割り当て記述子の上限（バイト）。
///
/// 規格上の上限ではなく**確保を跳ねさせないための蓋**。1 MiB は短形式で 13 万本以上に
/// あたり、実在するイメージでは数セクターに収まる。
const MAX_ALLOCATION_EXTENT_BYTES: usize = 1024 * 1024;

/// Short Allocation Descriptor のオンディスク長（ECMA-167 4/14.14.1）。
const SHORT_AD_SIZE: usize = 8;
/// Long Allocation Descriptor のオンディスク長（ECMA-167 4/14.14.2）。
const LONG_AD_SIZE: usize = 16;

/// 記述子タグ（先頭 16 バイト）を読む。
///
/// クレートの `DescriptorTag::from_disk_bytes` は `pub(crate)` なので、同じ並びを
/// ここで組み立てる。検査そのもの（[`DescriptorTag::validate`]）はクレートの実装を使う。
fn read_tag(buffer: &[u8]) -> DescriptorTag {
    DescriptorTag {
        tag_identifier: u16::from_le_bytes([buffer[0], buffer[1]]),
        descriptor_version: u16::from_le_bytes([buffer[2], buffer[3]]),
        tag_checksum: buffer[4],
        reserved: buffer[5],
        tag_serial_number: u16::from_le_bytes([buffer[6], buffer[7]]),
        descriptor_crc: u16::from_le_bytes([buffer[8], buffer[9]]),
        descriptor_crc_length: u16::from_le_bytes([buffer[10], buffer[11]]),
        tag_location: u32::from_le_bytes([buffer[12], buffer[13], buffer[14], buffer[15]]),
    }
}

/// OSTA CS0（圧縮 Unicode）で書かれた名前を復号する。
///
/// 先頭 1 バイトが圧縮 ID で、`8` は 1 バイト = 1 コードポイント（U+0000–U+00FF）、
/// `16` は **UTF-16BE**。16 のときに 1 コードユニットずつ `char` へ変換すると
/// **サロゲートペアが落ちる**——`hadris_udf::dir::decode_filename` がそうなっていて、
/// `emoji-😀.txt` が `emoji-.txt` になる。コードユニットを集めてから
/// `String::from_utf16_lossy` に掛ければペアが組める。
fn decode_cs0(data: &[u8]) -> String {
    let Some((&compression_id, content)) = data.split_first() else {
        return String::new();
    };
    match compression_id {
        8 => content.iter().map(|byte| char::from(*byte)).collect(),
        16 => {
            let units: Vec<u16> = content
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        }
        // 未知の圧縮 ID。名前として使える保証が無いので空にする（呼び出し側が落とす）。
        _ => String::new(),
    }
}

/// UDF のタイムスタンプ（ECMA-167 1/7.3）を `SystemTime` にする。
///
/// 記録されている年月日時分秒は `timezone_offset()`（UTC からの**分**）が指す時刻帯での
/// 値。オフセットが記録されていない（type = agreement / reserved）ときは UTC として
/// 読む——**日時を捨てるより、時刻帯だけずれる可能性を採る**。ISO 9660 側も
/// オフセット付きの現地時刻として同じように扱っている。
fn timestamp_to_system_time(timestamp: &UdfTimestamp) -> Option<SystemTime> {
    use chrono::{FixedOffset, TimeZone};

    if !timestamp.is_valid() {
        return None;
    }
    let offset_minutes = timestamp.timezone_offset().unwrap_or(0);
    let tz = FixedOffset::east_opt(offset_minutes as i32 * 60)?;
    let datetime = tz
        .with_ymd_and_hms(
            timestamp.year as i32,
            timestamp.month as u32,
            timestamp.day as u32,
            timestamp.hour as u32,
            timestamp.minute as u32,
            timestamp.second as u32,
        )
        .single()?;
    Some(SystemTime::from(datetime.with_timezone(&chrono::Utc)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FID を 1 件組み立てる。`from_bytes` はタグ識別子しか見ない（チェックサムや CRC は
    /// 見ない）ので、識別子と可変長部の辻褄だけ合わせればよい。
    fn build_fid(name: Option<&[u8]>, characteristics: u8, block: u32) -> Vec<u8> {
        let name = name.unwrap_or(&[]);
        let mut bytes = vec![0u8; FileIdentifierDescriptor::BASE_SIZE];
        // タグ識別子 257 = File Identifier Descriptor
        bytes[0..2].copy_from_slice(&257u16.to_le_bytes());
        bytes[16..18].copy_from_slice(&1u16.to_le_bytes()); // file version number
        bytes[18] = characteristics;
        bytes[19] = u8::try_from(name.len()).expect("テストの名前は 255 バイト以下");
        // ICB: extent_length(4) / logical_block_num(4) / partition_ref_num(2) / impl_use(6)
        bytes[20..24].copy_from_slice(&(SECTOR_SIZE as u32).to_le_bytes());
        bytes[24..28].copy_from_slice(&block.to_le_bytes());
        // implementation use length は 0 のまま
        bytes.extend_from_slice(name);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    }

    /// CS0 圧縮 ID 8 の名前バイト列。
    fn cs0_ascii(name: &str) -> Vec<u8> {
        let mut bytes = vec![8u8];
        bytes.extend_from_slice(name.as_bytes());
        bytes
    }

    /// 一覧に載せるのは普通の項目だけ。
    ///
    /// **`PARENT` と `DELETED` にはどちらも名前を入れてある**——実イメージの親 FID は
    /// 名前の長さが 0 なので、名前を空にすると「空だから落ちた」のか「親だから落ちた」のか
    /// 区別できず、フラグの検査を外す変異が素通りする。
    #[test]
    fn fids_drop_parent_deleted_and_undecodable_names() {
        let mut data = Vec::new();
        data.extend(build_fid(Some(&cs0_ascii("..")), 0x08, 2)); // PARENT
        data.extend(build_fid(Some(&cs0_ascii("gone.txt")), 0x04, 3)); // DELETED
        data.extend(build_fid(Some(&[7u8, b'x']), 0x00, 4)); // 未知の圧縮 ID
        data.extend(build_fid(Some(&cs0_ascii("keep.txt")), 0x00, 5));
        data.extend(build_fid(Some(&cs0_ascii("dir")), 0x02, 6)); // DIRECTORY は残す

        let visible = visible_fids(&data);
        assert_eq!(
            visible
                .iter()
                .map(|(name, icb)| (name.as_str(), icb.logical_block_num))
                .collect::<Vec<_>>(),
            vec![("keep.txt", 5), ("dir", 6)]
        );
    }

    /// 壊れた FID に当たったらその先は読まない（並びとして信用できない）。
    #[test]
    fn fids_stop_at_a_broken_descriptor() {
        let mut data = build_fid(Some(&cs0_ascii("first.txt")), 0x00, 5);
        let broken_at = data.len();
        data.extend(build_fid(Some(&cs0_ascii("second.txt")), 0x00, 6));
        // タグ識別子を FID 以外にする
        data[broken_at..broken_at + 2].copy_from_slice(&261u16.to_le_bytes());

        let visible = visible_fids(&data);
        assert_eq!(visible.len(), 1, "壊れた FID の先まで読んでいる");
        assert_eq!(visible[0].0, "first.txt");
    }

    // --- 割り当て記述子の種別（ECMA-167 4/14.14.1.1・PR#1865 のレビュー P1） ---
    //
    // [`gather_allocation`] は I/O を [`BlockReader`] の 1 穴に閉じてあるので、
    // **イメージを作らずに種別ごとの扱いを直接見られる**。実イメージ（IMAPI2FS 製）は
    // 記録済み extent 1 本で済むため、ここを実物のフィクスチャで測ろうとすると
    // 未記録も AED も一度も通らない。

    /// 検査用の偽イメージ。ブロック番号 → そのブロックの中身。
    struct FakeBlocks {
        blocks: std::collections::HashMap<u32, Vec<u8>>,
        /// 読みに行ったブロック。**未記録 extent で読みに行っていないこと**を見るために使う。
        read: std::cell::RefCell<Vec<u32>>,
    }

    impl FakeBlocks {
        fn new() -> Self {
            Self {
                blocks: std::collections::HashMap::new(),
                read: std::cell::RefCell::new(Vec::new()),
            }
        }

        fn with(mut self, block: u32, bytes: Vec<u8>) -> Self {
            self.blocks.insert(block, bytes);
            self
        }

        /// そのブロックを「前の内容が残っている」状態にする（未記録 extent の対照）。
        fn with_leftovers(self, block: u32) -> Self {
            self.with(block, vec![0xAB; SECTOR_SIZE])
        }

        fn reader(&self) -> impl FnMut(u32, &mut [u8]) -> Result<(), AppError> + '_ {
            move |block, buffer| {
                self.read.borrow_mut().push(block);
                let source = self
                    .blocks
                    .get(&block)
                    .ok_or_else(|| AppError::ArchiveError("fake: no such block".into()))?;
                if source.len() < buffer.len() {
                    return Err(AppError::ArchiveError("fake: block too short".into()));
                }
                buffer.copy_from_slice(&source[..buffer.len()]);
                Ok(())
            }
        }
    }

    /// 短形式の割り当て記述子 1 本。`kind` は extent 種別（上位 2 bit）。
    fn short_ad(length: u32, block: u32, kind: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(SHORT_AD_SIZE);
        bytes.extend_from_slice(&(length | (kind << 30)).to_le_bytes());
        bytes.extend_from_slice(&block.to_le_bytes());
        bytes
    }

    /// ECMA-167 の CRC-ITU（多項式 0x1021・初期値 0）。AED を本物の形で組むために要る。
    fn crc16_itu(data: &[u8]) -> u16 {
        let mut crc: u16 = 0;
        for &byte in data {
            let mut x = ((crc >> 8) ^ (byte as u16)) & 0xFF;
            x ^= x >> 4;
            crc = (crc << 8) ^ (x << 12) ^ (x << 5) ^ x;
        }
        crc
    }

    /// 記述子タグのチェックサム。4 バイト目（チェックサム自身）を除いた総和。
    fn tag_checksum(descriptor: &[u8]) -> u8 {
        descriptor[..DescriptorTag::SIZE]
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 4)
            .fold(0u8, |sum, (_, byte)| sum.wrapping_add(*byte))
    }

    /// `DescriptorCRCLength` の取りうる 2 つの形（UDF 2.60 §2.3.11.1）。
    ///
    /// **両方を通すこと自体が検査**になる——ヘッダーだけを `verify_crc` へ渡す実装は
    /// [`AedCrc::WholeDescriptor`] を必ず落とすが、[`AedCrc::HeaderOnly`] だけで測ると
    /// その退行が見えない。
    #[derive(Clone, Copy)]
    enum AedCrc {
        /// 8（タグを除いたヘッダーぶんだけ）。
        HeaderOnly,
        /// 8 + LengthOfAllocationDescriptors（割り当て記述子まで含める）。
        WholeDescriptor,
    }

    /// Allocation Extent Descriptor を 1 ブロック分組み立てる。タグの検査
    /// （チェックサム・CRC・記録位置）を通る本物の形にする。
    fn allocation_extent(block: u32, descriptors: &[u8], crc: AedCrc) -> Vec<u8> {
        let mut payload = vec![0u8; ALLOCATION_EXTENT_PAYLOAD_SIZE];
        // 直前の AED の位置は 0（先頭）、続く記述子の長さ。
        payload[4..8].copy_from_slice(&(descriptors.len() as u32).to_le_bytes());
        payload.extend_from_slice(descriptors);

        let crc_length = match crc {
            AedCrc::HeaderOnly => ALLOCATION_EXTENT_PAYLOAD_SIZE,
            AedCrc::WholeDescriptor => ALLOCATION_EXTENT_PAYLOAD_SIZE + descriptors.len(),
        };

        let mut tag = [0u8; DescriptorTag::SIZE];
        tag[0..2].copy_from_slice(&258u16.to_le_bytes()); // AllocationExtentDescriptor
        tag[2..4].copy_from_slice(&2u16.to_le_bytes()); // descriptor version
        tag[8..10].copy_from_slice(&crc16_itu(&payload[..crc_length]).to_le_bytes());
        tag[10..12].copy_from_slice(&(crc_length as u16).to_le_bytes());
        tag[12..16].copy_from_slice(&block.to_le_bytes());
        tag[4] = tag_checksum(&tag);

        let mut out = Vec::with_capacity(SECTOR_SIZE);
        out.extend_from_slice(&tag);
        out.extend_from_slice(&payload);
        out.resize(SECTOR_SIZE, 0);
        out
    }

    fn gather(descriptors: &[u8], wanted: usize, image: &FakeBlocks) -> Result<Vec<u8>, AppError> {
        let mut reader = image.reader();
        gather_allocation(descriptors, AllocationType::Short, wanted, &mut reader)
    }

    /// 記録済み extent は順に連結される。
    #[test]
    fn recorded_extents_are_concatenated() {
        let image = FakeBlocks::new()
            .with(10, b"abcd".repeat(SECTOR_SIZE / 4))
            .with(11, b"WXYZ".repeat(SECTOR_SIZE / 4));
        let mut ads = short_ad(4, 10, 0);
        ads.extend(short_ad(3, 11, 0));

        assert_eq!(gather(&ads, 64, &image).unwrap(), b"abcdWXY");
    }

    /// **未記録 extent はゼロ**。その位置に前の内容が残っていても読みに行かない
    /// ——読むと別のファイルの断片をこのファイルの中身として返す。
    #[test]
    fn unrecorded_extents_are_zero_filled() {
        for kind in [1u32, 2] {
            let image = FakeBlocks::new()
                .with(10, b"abcd".repeat(SECTOR_SIZE / 4))
                .with_leftovers(11);
            let mut ads = short_ad(4, 10, 0);
            ads.extend(short_ad(3, 11, kind));

            assert_eq!(
                gather(&ads, 64, &image).unwrap(),
                b"abcd\0\0\0",
                "種別 {kind} を記録済みとして読んでいる"
            );
            assert_eq!(
                *image.read.borrow(),
                vec![10],
                "種別 {kind} のブロックを読みに行っている"
            );
        }
    }

    /// AED を指す `NextExtent` の割り当て記述子。
    fn next_extent_ad(block: u32, descriptors: &[u8]) -> Vec<u8> {
        short_ad(
            (ALLOCATION_EXTENT_HEADER_SIZE + descriptors.len()) as u32,
            block,
            3,
        )
    }

    /// `NextExtent` は中身ではなく **Allocation Extent Descriptor** を指す。
    /// 中身として読むと AED 自身のバイト列を返し、続きの extent も落とす。
    ///
    /// **`DescriptorCRCLength` の 2 つの形の両方で通す**——ヘッダーの 8 バイトだけを
    /// `verify_crc` へ渡す実装は、割り当て記述子まで CRC に含める正規な AED を
    /// 「長さ不足」で必ず落とす（`verify_crc` は `data.len() < crc_length` を無条件に
    /// `false` で返す）。片方だけで測ると、その退行が見えない。
    #[test]
    fn next_extent_follows_the_allocation_extent_descriptor() {
        for crc in [AedCrc::HeaderOnly, AedCrc::WholeDescriptor] {
            let continued = short_ad(3, 11, 0);
            let image = FakeBlocks::new()
                .with(10, b"abcd".repeat(SECTOR_SIZE / 4))
                .with(11, b"WXYZ".repeat(SECTOR_SIZE / 4))
                .with(20, allocation_extent(20, &continued, crc));

            let mut ads = short_ad(4, 10, 0);
            ads.extend(next_extent_ad(20, &continued));

            assert_eq!(gather(&ads, 64, &image).unwrap(), b"abcdWXY");
        }
    }

    /// `DescriptorCRCLength` は 8 か `8 + 記述子の長さ` のどちらか（UDF 2.60 §2.3.11.1）。
    /// それ以外は CRC が任意の前半だけを覆う形になるので受け取らない。
    #[test]
    fn an_allocation_extent_with_an_odd_crc_length_is_rejected() {
        let continued = short_ad(3, 11, 0);
        let mut aed = allocation_extent(20, &continued, AedCrc::WholeDescriptor);
        // 8 でも 8 + 記述子長 でもない値へ差し替える（CRC 自体はその範囲で正しくする）。
        let odd = ALLOCATION_EXTENT_PAYLOAD_SIZE + continued.len() - 1;
        aed[10..12].copy_from_slice(&(odd as u16).to_le_bytes());
        let crc = crc16_itu(&aed[DescriptorTag::SIZE..DescriptorTag::SIZE + odd]);
        aed[8..10].copy_from_slice(&crc.to_le_bytes());
        aed[4] = tag_checksum(&aed);

        let image = FakeBlocks::new()
            .with(11, b"WXYZ".repeat(SECTOR_SIZE / 4))
            .with(20, aed);

        assert!(
            gather(&next_extent_ad(20, &continued), 64, &image).is_err(),
            "CRC の対象範囲が規定外の AED を受け取っている"
        );
    }

    /// CRC が合わない AED は受け取らない。
    #[test]
    fn an_allocation_extent_with_a_bad_crc_is_rejected() {
        let continued = short_ad(3, 11, 0);
        let mut aed = allocation_extent(20, &continued, AedCrc::WholeDescriptor);
        // 割り当て記述子側を 1 バイト書き換える。CRC に含まれる範囲なので合わなくなる。
        aed[ALLOCATION_EXTENT_HEADER_SIZE] ^= 0xFF;

        let image = FakeBlocks::new()
            .with(11, b"WXYZ".repeat(SECTOR_SIZE / 4))
            .with(20, aed);

        assert!(
            gather(&next_extent_ad(20, &continued), 64, &image).is_err(),
            "CRC の合わない AED を受け取っている"
        );
    }

    /// AED が自分自身（や既に見たブロック）を指す並びは、辿り続けると戻ってこない。
    #[test]
    fn an_allocation_extent_cycle_is_rejected() {
        let looping = short_ad(
            (ALLOCATION_EXTENT_HEADER_SIZE + SHORT_AD_SIZE) as u32,
            20,
            3,
        );
        let image =
            FakeBlocks::new().with(20, allocation_extent(20, &looping, AedCrc::WholeDescriptor));

        assert!(
            gather(&next_extent_ad(20, &looping), 64, &image).is_err(),
            "循環した AED を辿り続けている"
        );
    }

    /// 上限を超える分は組み立てない（`read_entry_bounded` の契約・#1091）。
    #[test]
    fn gathering_stops_at_the_wanted_length() {
        let image = FakeBlocks::new()
            .with(10, b"abcd".repeat(SECTOR_SIZE / 4))
            .with(11, b"WXYZ".repeat(SECTOR_SIZE / 4));
        let mut ads = short_ad(4, 10, 0);
        ads.extend(short_ad(4, 11, 0));

        assert_eq!(gather(&ads, 2, &image).unwrap(), b"ab");
        assert_eq!(
            *image.read.borrow(),
            vec![10],
            "上限に達した後のブロックまで読んでいる"
        );
    }

    /// 中身が ICB に直接入っている形（小さなファイル）。
    #[test]
    fn embedded_data_comes_from_the_descriptor_area() {
        let image = FakeBlocks::new();
        let mut reader = image.reader();
        assert_eq!(
            gather_allocation(b"inline", AllocationType::Embedded, 64, &mut reader).unwrap(),
            b"inline"
        );
        assert_eq!(
            gather_allocation(b"inline", AllocationType::Embedded, 3, &mut reader).unwrap(),
            b"inl"
        );
        assert!(image.read.borrow().is_empty(), "埋め込みで読みに行っている");
    }

    /// 未対応の形は**エラーにする**——黙って別のバイト列を返さない。
    #[test]
    fn extended_allocation_descriptors_are_rejected() {
        let image = FakeBlocks::new();
        let mut reader = image.reader();
        assert!(gather_allocation(&[0u8; 16], AllocationType::Extended, 64, &mut reader).is_err());
    }

    /// 圧縮 ID 8 は 1 バイト = 1 コードポイント。
    #[test]
    fn cs0_decodes_eight_bit_names() {
        assert_eq!(decode_cs0(&[8, b'h', b'i']), "hi");
        // U+00E9（é）は 8 ビットの範囲に入る。
        assert_eq!(decode_cs0(&[8, b'c', 0xE9]), "cé");
    }

    /// 圧縮 ID 16 は UTF-16BE。**サロゲートペアが組めること**がここの主眼で、
    /// 1 コードユニットずつ `char::from_u32` に掛ける実装（クレート側）だと落ちる。
    #[test]
    fn cs0_decodes_surrogate_pairs() {
        let mut data = vec![16u8];
        for unit in "あ😀".encode_utf16() {
            data.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_cs0(&data), "あ😀");
    }

    /// 空の名前と未知の圧縮 ID は空文字列。呼び出し側が落とす。
    #[test]
    fn cs0_rejects_unknown_compression() {
        assert_eq!(decode_cs0(&[]), "");
        assert_eq!(decode_cs0(&[7, b'x']), "");
    }

    /// 時刻帯の適用。UTC 記録（type = 0 / offset = 0）と現地時刻記録の両方を見る。
    #[test]
    fn timestamps_apply_the_recorded_offset() {
        let base = UdfTimestamp {
            type_and_tz: 0,
            year: 2026,
            month: 8,
            day: 24,
            hour: 11,
            minute: 49,
            second: 39,
            centiseconds: 0,
            hundreds_of_microseconds: 0,
            microseconds: 0,
        };
        let utc = timestamp_to_system_time(&base).expect("UTC 記録を読める");

        // type = 1（現地時刻）、offset = +540 分（JST）。同じ瞬間を指すには
        // 記録上の時刻が 9 時間進んでいる必要がある。
        let local = UdfTimestamp {
            type_and_tz: (1 << 12) | 540,
            hour: 20,
            ..base
        };
        assert_eq!(
            timestamp_to_system_time(&local).expect("現地時刻記録を読める"),
            utc,
            "オフセットを適用していないと 9 時間ずれる"
        );
    }

    /// ありえない日付は落とす（`chrono` の変換が失敗する前に弾く）。
    #[test]
    fn invalid_timestamps_are_dropped() {
        let broken = UdfTimestamp {
            type_and_tz: 0,
            year: 2026,
            month: 13,
            day: 40,
            hour: 25,
            minute: 0,
            second: 0,
            centiseconds: 0,
            hundreds_of_microseconds: 0,
            microseconds: 0,
        };
        assert!(timestamp_to_system_time(&broken).is_none());
    }

    // ── 読み口の記録（#2088）────────────────────────────────────────────────

    /// **子の ICB を読む途中で読み口が再開し切れなければ、「読めない 1 件」として飛ばさず
    /// `Io` で返る**（#2088）。飛ばすと瞬断がその 1 件の欠けた一覧に化ける。
    ///
    /// 子の ICB はディレクトリ本体より前の位置にもありうるので、位置ではなく**呼び出し回数**で
    /// 落とす——`read_dir` はルートの ICB（1 回目）・本体（2 回目）・最初の子の ICB（3 回目）の
    /// 順に読む。
    #[test]
    fn a_source_failure_while_reading_a_child_icb_is_not_skipped() {
        use crate::infrastructure::local_filesystem::archive_source::ArchiveSource;
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let mut fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        fixture.push("tests/fixtures/udf_only.iso");
        let script = Script::new(std::fs::read(fixture).unwrap());
        let reads = script.reads.clone();
        let scheduler = script.scheduler();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        let failure = source.failure();
        let view =
            UdfView::open_with(SharedSource::new(source), failure).expect("UDF として開ける");

        // 開いた直後を基準に、3 回目の read（最初の子の ICB）から落とし続ける。
        let base = reads.get();
        for _ in 0..10 {
            scheduler.schedule_read_failure_on_call(base + 3, ERROR_UNEXP_NET_ERR.0 as i32);
        }

        let err = view
            .read_dir(&view.root())
            .map(|entries| entries.len())
            .expect_err("読み口が失敗し続けているのに一覧が返った（子を飛ばしている）");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "Io(59) ではなく別の分類で戻った: {err:?}"
        );
        assert_eq!(
            reads.get(),
            base + 3 + 3,
            "落ちたのが 3 回目の read（最初の子の ICB）でない——ルートの ICB や本体で落ちて \
             いるなら、この検査は子を飛ばす変異を捕まえていない"
        );
    }
}
