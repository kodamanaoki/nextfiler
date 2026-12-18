//! The UDF namespace inside an ISO image (#1856).
//!
//! What is left to `hadris-udf` is **only opening the volume** — resolving the volume
//! recognition sequence (VRS), the Anchor Volume Descriptor Pointer, the volume descriptor
//! sequence and the File Set Descriptor, plus checking descriptor types and tags and cutting out
//! FIDs. Walking directories and reading ICBs is done here.
//!
//! **There are three reasons for not going through the crate's listing (`UdfDir` /
//! `read_file`).**
//!
//! 1. `UdfDirEntry` has no modification time. The ISO 9660 side does report times, so going
//!    through it would drop the date column for an `ISO 9660 + UDF` ISO.
//! 2. There is no way to read only the head (`read_file` reads everything). That cannot satisfy
//!    the contract of [`ArchiveProvider::read_entry_bounded`] — "do not extract anything past
//!    the limit" (#1091).
//! 3. `hadris_udf::dir::decode_filename` feeds CS0 compression ID 16 (UTF-16BE) to
//!    `char::from_u32` one code unit at a time, so **surrogate pairs are silently dropped**
//!    (measured: `emoji-😀.txt` becomes `emoji-.txt`). The raw bytes do not survive in
//!    `UdfDirEntry`, so as long as the crate's listing is used this cannot be fixed from the
//!    outside.
//!
//! All three are **solved at once by reading the ICB ourselves, once**. The crate's listing
//! re-reads each child's ICB just to fill in the type and size (the "one extra seek per file" in
//! Known Limitations), so walking on our own also removes that duplication — with **one
//! exception, directly under the root**: [`UdfView::open_with`] goes through `root_dir()` to get
//! the root's ICB, which reads them twice (the reason and the measurements are there).
//!
//! [`ArchiveProvider::read_entry_bounded`]: crate::domain::archive_provider::ArchiveProvider::read_entry_bounded

// The on-disk structs of `hadris-udf` are `bytemuck::Pod`, and the raw bytes that were read are
// interpreted directly as numbers (the crate's own `into_native` also relies on `to_le()` = an
// identity conversion on little endian). On a big-endian target it would silently read different
// values, so stop the build before anything breaks quietly. NextFiler targets x86_64 and ARM64.
#[cfg(target_endian = "big")]
compile_error!("the UDF on-disk structs are read assuming little endian");

use super::{SharedSource, skip_or_io};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::filetime_utils::datetime_to_system_time;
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

/// The ICB that points at one entry. UDF points at both directories and files with it, and
/// **it also carries the identity** (used to decide whether a scan has come back to the same
/// directory).
pub(super) type IcbRef = LongAllocationDescriptor;

/// One entry obtained by a scan.
pub(super) struct UdfEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
    /// This entry's own ICB. For a directory it is the entry point of the next scan; for a file,
    /// the entry point of a read.
    pub icb: IcbRef,
}

/// An opened UDF volume.
pub(super) struct UdfView<'a> {
    /// The image itself, taken back from `UdfVolume`. Both scanning and reading use this single
    /// handle (the reader shared with the ISO 9660 attempt; #2088).
    file: SharedSource<'a>,
    /// The record of reader failures. It is checked before a child ICB is treated as "one
    /// unreadable entry" (#2088).
    failure: SourceFailure,
    /// The start sector of the partition. Logical block numbers are relative to it.
    partition_start: u32,
    /// The ICB of the root directory.
    root: IcbRef,
    /// The total length of the image. An upper bound so that **nothing is allocated from a
    /// tampered length** (same intent as #1091).
    image_len: u64,
}

impl<'a> UdfView<'a> {
    /// Opens it as UDF. For an ISO without UDF this is `Err` — `parse_vrs` scans only 16 sectors
    /// from LBA 16 looking for `BEA01` / `NSR0x` / `TEA01`, so a miss is cheap.
    ///
    /// **Check the reader's record first** (#2088). If `UdfVolume::open` / `root_dir` wrap a
    /// reader failure in their own error, the caller (`IsoView::open_with`) treats it as "not
    /// UDF" and falls back to ISO 9660. When there is a record, return it as `AppError::Io`.
    pub(super) fn open_with(
        source: SharedSource<'a>,
        failure: SourceFailure,
    ) -> Result<Self, AppError> {
        let volume = UdfVolume::open(source).map_err(|e| {
            failure_or_io(&failure, e, |e| {
                AppError::ArchiveError(ErrorDetail::with_diagnostic(
                    "error-detail-archive-damaged",
                    format!("udf: {e:?}"),
                ))
            })
        })?;
        let partition_start = volume.info().partition_start;

        // The root's ICB is in the File Set Descriptor, but `UdfVolume` does not expose it.
        // By ECMA-167 4/14.4.3, the first FID of a directory is the `PARENT` entry that points at
        // the parent, and **the root's one points at the root itself**. Only here do we borrow the
        // crate's listing, to take that ICB.
        //
        // This one call **reads the child ICBs directly under the root an extra time** (because
        // the crate fills in the size). 1.0 to 1.3 ms for 500 entries in the root, 11 to 15 µs
        // for a normal root (a few entries) (measured). Avoiding it would mean owning the scan of
        // the volume descriptor sequence and the resolution of the partition map, and that carries
        // branches (multiple partitions) that the images at hand cannot confirm. **The design of
        // reopening the image on every call already scales with the item count**, so this only
        // adds a constant factor; we took the option that can be verified.
        let root = volume
            .root_dir()
            .map_err(|e| {
                failure_or_io(&failure, e, |e| {
                    AppError::ArchiveError(ErrorDetail::with_diagnostic(
                        "error-detail-archive-damaged",
                        format!("udf root: {e:?}"),
                    ))
                })
            })?
            .all_entries()
            .find(|entry| entry.is_parent())
            .map(|entry| entry.icb)
            .ok_or_else(|| {
                // `all_entries` silently ends at an unreadable FID, so check the record first
                // here too.
                failure_or_io(&failure, (), |()| {
                    AppError::ArchiveError(ErrorDetail::with_diagnostic(
                        "error-detail-archive-damaged",
                        "udf root: the root directory has no parent FID",
                    ))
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

    /// The root directory.
    pub(super) fn root(&self) -> IcbRef {
        self.root
    }

    /// Returns the entries directly under a directory, in recorded order.
    ///
    /// The `PARENT` (`..`) and `DELETED` FIDs are dropped. Names are [decoded by us](decode_cs0)
    /// from CS0.
    pub(super) fn read_dir(&self, dir: &IcbRef) -> Result<Vec<UdfEntry>, AppError> {
        let icb = self.read_icb(dir)?;
        if !icb.is_dir {
            return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "udf: not a directory",
            )));
        }
        // The whole directory body is needed. `information_length` can be tampered with, so the
        // allocation is bounded by the image length (done by [`Self::read_bytes`]).
        let fid_data = self.read_bytes(&icb, icb.size)?;

        let mut entries = Vec::new();
        for (name, icb) in visible_fids(&fid_data) {
            // The type, size and modification time are in the child's ICB, not in the FID. One
            // unreadable entry does not drop the whole directory — the ISO 9660 side also skips
            // a broken record. But **a reader failure is not skipped** (#2088) — skipping it
            // would turn a momentary NAS drop into an "incomplete listing".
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

    /// Reads the entry's contents. If `limit` is `Some`, **it allocates and reads at most the first
    /// `limit` bytes**.
    pub(super) fn read_file(
        &self,
        entry_icb: &IcbRef,
        limit: Option<u64>,
    ) -> Result<Vec<u8>, AppError> {
        let icb = self.read_icb(entry_icb)?;
        if icb.is_dir {
            return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "udf: a directory cannot be read as a file",
            )));
        }
        self.read_bytes(&icb, limit.unwrap_or(icb.size))
    }

    /// Reads one sector of an ICB (File Entry / Extended File Entry) and extracts the values
    /// needed.
    fn read_icb(&self, icb: &IcbRef) -> Result<Icb, AppError> {
        let block = icb.logical_block_num;
        let sector = self.partition_start as u64 + block as u64;
        let mut buffer = vec![0u8; SECTOR_SIZE];
        self.read_exact_at(sector * SECTOR_SIZE as u64, &mut buffer)?;

        let tag = read_tag(&buffer);
        let identifier = tag.identifier();
        // The first argument of `validate` is the "expected tag". An ICB **accepts two kinds**,
        // so pass the identifier itself here to apply only the remaining checks (checksum,
        // version, reserved bytes, recorded position), and tell the kinds apart in the `match`
        // below.
        tag.validate(identifier, block).map_err(|e| {
            AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                format!("udf icb: {e:?}"),
            ))
        })?;
        // Check the CRC too. The crate's `validate_bytes` does the same in the same order, but
        // it is `pub(crate)` and out of reach.
        if tag.descriptor_crc_length > 0 && !tag.verify_crc(&buffer[DescriptorTag::SIZE..]) {
            return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "udf icb: descriptor CRC mismatch",
            )));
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
                return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                    "error-detail-archive-damaged",
                    format!("udf icb: unexpected descriptor tag {other:?}"),
                )));
            }
        };

        // `extended_attributes_length` and `allocation_descriptors_length` are both on-disk
        // u32, so a broken image can point outside the sector.
        let end = alloc_offset
            .checked_add(alloc_length)
            .filter(|end| *end <= buffer.len())
            .ok_or_else(|| {
                AppError::ArchiveError(ErrorDetail::with_diagnostic(
                    "error-detail-archive-damaged",
                    "udf icb: allocation descriptors point outside the sector",
                ))
            })?;

        Ok(Icb {
            is_dir,
            size,
            last_modified: timestamp_to_system_time(&modified),
            allocation_type,
            allocation: buffer[alloc_offset..end].to_vec(),
        })
    }

    /// Follows the ICB's allocation descriptors and reads up to the first `limit` bytes.
    ///
    /// The allocation cap is `min(declared size, limit, image length)`, so even a false
    /// `information_length` does not lead to an oversized allocation (the same idea as
    /// `read_entry_prefix` on the ISO 9660 side). Assembling the contents is done by
    /// [`gather_allocation`] — to confine I/O to this one place and let tests look at the handling
    /// of extent kinds directly.
    fn read_bytes(&self, icb: &Icb, limit: u64) -> Result<Vec<u8>, AppError> {
        let wanted = icb.size.min(limit).min(self.image_len);
        let wanted = usize::try_from(wanted).map_err(|_| {
            AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "udf entry does not fit in memory",
            ))
        })?;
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

    /// Fills `buffer` from `at` in the image. A request that goes outside the image is rejected
    /// first — left to `read_exact`, even a broken image would get its allocation done.
    fn read_exact_at(&self, at: u64, buffer: &mut [u8]) -> Result<(), AppError> {
        if at.saturating_add(buffer.len() as u64) > self.image_len {
            return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "udf: read past the end of the image",
            )));
        }
        // `SharedSource` is a cloned handle holding a `RefCell` inside, so the reader can be taken
        // from `&self`.
        let mut file = self.file.clone();
        file.seek(SeekFrom::Start(at)).map_err(AppError::Io)?;
        file.read_exact(buffer).map_err(AppError::Io)
    }
}

/// The values taken from an ICB that scanning and reading need.
struct Icb {
    is_dir: bool,
    size: u64,
    last_modified: Option<SystemTime>,
    allocation_type: AllocationType,
    /// The sequence of allocation descriptors (a copy cut out of the ICB sector).
    allocation: Vec<u8>,
}

/// Picks "the items to put in the listing" out of a sequence of File Identifier Descriptors.
///
/// **It does no I/O** — so that tests can look directly at what it drops. It drops three kinds:
///
/// - `PARENT` (`..`). In a real image its name length is 0, but **do not substitute "the name is
///   empty"** — then the parent would be dropped not "because it is the parent" but "because it
///   happens to be empty".
/// - `DELETED`. It does not appear in a mastered image but remains in packet-written UDF. The
///   name is present as usual, so unless it is dropped here the item that was supposedly deleted
///   shows up in the listing.
/// - Those whose name could not be decoded (an unknown CS0 compression ID). They are of no use
///   for display or for checking.
fn visible_fids(fid_data: &[u8]) -> Vec<(String, IcbRef)> {
    let mut entries = Vec::new();
    let mut offset = 0usize;
    while offset + FileIdentifierDescriptor::BASE_SIZE <= fid_data.len() {
        let Ok((fid, variable)) = FileIdentifierDescriptor::from_bytes(&fid_data[offset..]) else {
            // If the tag is broken, what follows cannot be trusted as a sequence.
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

/// The reader of bytes from a logical block in the partition.
///
/// The **only hole** through which [`gather_allocation`] touches I/O; tests pass a closure that
/// returns a copy of the image. Following an Allocation Extent Descriptor needs a read in the
/// middle of the scan, so it cannot be split into "resolve all descriptors, then read".
type BlockReader<'a> = dyn FnMut(u32, &mut [u8]) -> Result<(), AppError> + 'a;

/// Follows a sequence of allocation descriptors and assembles up to the first `wanted` bytes.
///
/// The handling depends on the **extent kind** (the upper 2 bits of `extent_length`; ECMA-167
/// 4/14.14.1.1). `length()` merely drops those 2 bits, so **reading everything as "recorded
/// contents" by looking only at the length silently returns different bytes**:
///
/// - `RecordedAllocated` — read from that position.
/// - `AllocatedNotRecorded` / `NotAllocatedNotRecorded` — not recorded, so the contents are
///   zeros. That sector on the image may **still hold its previous contents**, and reading it
///   would return a fragment of another file.
/// - `NextExtent` — what is there is not file contents but an Allocation Extent Descriptor
///   (tag 258) followed by more allocation descriptors. Read as contents, it **returns the AED
///   itself and drops all the remaining extents** (a fragmented file whose descriptors do not
///   fit in the ICB takes this form).
fn gather_allocation(
    descriptors: &[u8],
    kind: AllocationType,
    wanted: usize,
    read_block: &mut BlockReader<'_>,
) -> Result<Vec<u8>, AppError> {
    // **Do not allocate `wanted` up front.** `wanted` is only capped by the image length, so if a
    // large image holds an entry that merely declares itself huge while its real size is a few
    // KiB, only the allocation before the read would go through (the same shape as #1091). Grow
    // only by what has been assembled.
    let mut out = Vec::new();

    let step = match kind {
        // The contents sit directly inside the ICB sector (a small file, an empty directory).
        AllocationType::Embedded => {
            let take = descriptors.len().min(wanted);
            out.extend_from_slice(&descriptors[..take]);
            return Ok(out);
        }
        AllocationType::Short => SHORT_AD_SIZE,
        AllocationType::Long => LONG_AD_SIZE,
        AllocationType::Extended => {
            return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "udf: extended allocation descriptors are not supported",
            )));
        }
    };

    let mut current = descriptors.to_vec();
    // A sequence in which an AED points at itself or at a block already seen never comes back
    // if followed.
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
            return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "udf: allocation extent descriptors form a cycle",
            )));
        }
        current = read_allocation_extent(block, length, read_block)?;
    }
    Ok(out)
}

/// Extracts (length, logical block number, extent kind) from one allocation descriptor.
fn decode_allocation_descriptor(chunk: &[u8], step: usize) -> (u32, u32, ExtentType) {
    if step == SHORT_AD_SIZE {
        let ad = bytemuck::pod_read_unaligned::<ShortAllocationDescriptor>(chunk);
        (ad.length(), ad.extent_position, ad.extent_type())
    } else {
        let ad = bytemuck::pod_read_unaligned::<LongAllocationDescriptor>(chunk);
        (ad.length(), ad.logical_block_num, ad.extent_type())
    }
}

/// Reads an Allocation Extent Descriptor (ECMA-167 4/14.5) and returns the allocation descriptors
/// that follow.
///
/// The sequence starts right after the AED header (tag 16 + the position of the previous AED 4 +
/// the descriptor length 4). The length uses the AED's own declaration and is **also capped from
/// above by the `NextExtent` extent length** — both are on-disk values, so trusting only one of
/// them makes the allocation jump.
///
/// **The CRC is checked after reading the whole AED.** By UDF 2.60 §2.3.11.1,
/// `DescriptorCRCLength` is **either 8 or `8 + LengthOfAllocationDescriptors`**, and the latter is
/// commonly used even by a conforming AED. If only the 8 header bytes are passed to `verify_crc`,
/// it returns `false` unconditionally for the insufficient length, so **a valid fragmented file
/// is always rejected** (pointed out in PR#1865). An AED whose length is neither of the two is
/// rejected, because its CRC would cover an arbitrary first part only.
fn read_allocation_extent(
    block: u32,
    extent_length: u32,
    read_block: &mut BlockReader<'_>,
) -> Result<Vec<u8>, AppError> {
    let mut header = [0u8; ALLOCATION_EXTENT_HEADER_SIZE];
    read_block(block, &mut header)?;

    let tag = read_tag(&header);
    tag.validate(TagIdentifier::AllocationExtentDescriptor, block)
        .map_err(|e| {
            AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                format!("udf aed: {e:?}"),
            ))
        })?;

    let declared = u32::from_le_bytes([header[20], header[21], header[22], header[23]]) as usize;
    let room = (extent_length as usize).saturating_sub(ALLOCATION_EXTENT_HEADER_SIZE);
    // An AED whose declaration does not fit in its own extent is broken. Truncating it silently
    // would also make the CRC's covered range disagree with the declaration, mixing "broken but
    // passes" with "correct but fails".
    if declared > room {
        return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-archive-damaged",
            "udf aed: allocation descriptors do not fit the extent",
        )));
    }
    if declared > MAX_ALLOCATION_EXTENT_BYTES {
        return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-archive-damaged",
            "udf aed: allocation descriptor area is implausibly large",
        )));
    }

    let mut area = vec![0u8; ALLOCATION_EXTENT_HEADER_SIZE + declared];
    read_block(block, &mut area)?;

    let crc_length = tag.descriptor_crc_length as usize;
    if crc_length != ALLOCATION_EXTENT_PAYLOAD_SIZE
        && crc_length != ALLOCATION_EXTENT_PAYLOAD_SIZE + declared
    {
        return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-archive-damaged",
            "udf aed: unexpected descriptor CRC length",
        )));
    }
    if !tag.verify_crc(&area[DescriptorTag::SIZE..]) {
        return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-archive-damaged",
            "udf aed: descriptor CRC mismatch",
        )));
    }

    area.drain(..ALLOCATION_EXTENT_HEADER_SIZE);
    Ok(area)
}

/// The header length of an Allocation Extent Descriptor (tag 16 + previous position 4 +
/// descriptor length 4).
const ALLOCATION_EXTENT_HEADER_SIZE: usize = 24;

/// The length of an AED without the tag (previous position 4 + descriptor length 4). It is the
/// basis of the two values `DescriptorCRCLength` can take.
const ALLOCATION_EXTENT_PAYLOAD_SIZE: usize = ALLOCATION_EXTENT_HEADER_SIZE - DescriptorTag::SIZE;

/// The upper limit (in bytes) of allocation descriptors one AED can hold.
///
/// Not a limit from the specification but **a lid to keep the allocation from jumping**. 1 MiB
/// corresponds to more than 130,000 descriptors in the short form, and real images fit in a few
/// sectors.
const MAX_ALLOCATION_EXTENT_BYTES: usize = 1024 * 1024;

/// The on-disk length of a Short Allocation Descriptor (ECMA-167 4/14.14.1).
const SHORT_AD_SIZE: usize = 8;
/// The on-disk length of a Long Allocation Descriptor (ECMA-167 4/14.14.2).
const LONG_AD_SIZE: usize = 16;

/// Reads a descriptor tag (the first 16 bytes).
///
/// The crate's `DescriptorTag::from_disk_bytes` is `pub(crate)`, so the same layout is built
/// here. The check itself ([`DescriptorTag::validate`]) uses the crate's implementation.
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

/// Decodes a name written in OSTA CS0 (compressed Unicode).
///
/// The first byte is the compression ID: `8` is 1 byte = 1 code point (U+0000–U+00FF), and `16`
/// is **UTF-16BE**. Converting one code unit at a time to `char` for 16 **drops surrogate
/// pairs** — that is how `hadris_udf::dir::decode_filename` behaves, and it turns
/// `emoji-😀.txt` into `emoji-.txt`. Collecting the code units first and passing them to
/// `String::from_utf16_lossy` lets the pairs be assembled.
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
        // An unknown compression ID. There is no guarantee it is usable as a name, so make it
        // empty (the caller drops it).
        _ => String::new(),
    }
}

/// Turns a UDF timestamp (ECMA-167 1/7.3) into a `SystemTime`.
///
/// The recorded year, month, day, hour, minute and second are values in the time zone that
/// `timezone_offset()` (**minutes** from UTC) points at. When no offset is recorded (type =
/// agreement / reserved), they are read as UTC — **we accept the possibility that only the time
/// zone is off rather than discarding the time**. The ISO 9660 side treats it the same way, as a
/// local time with an offset.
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
    datetime_to_system_time(&datetime)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds one FID. `from_bytes` looks only at the tag identifier (not at the checksum or
    /// CRC), so it is enough to make the identifier and the variable-length part consistent.
    fn build_fid(name: Option<&[u8]>, characteristics: u8, block: u32) -> Vec<u8> {
        let name = name.unwrap_or(&[]);
        let mut bytes = vec![0u8; FileIdentifierDescriptor::BASE_SIZE];
        // Tag identifier 257 = File Identifier Descriptor
        bytes[0..2].copy_from_slice(&257u16.to_le_bytes());
        bytes[16..18].copy_from_slice(&1u16.to_le_bytes()); // file version number
        bytes[18] = characteristics;
        bytes[19] = u8::try_from(name.len()).expect("test names are at most 255 bytes");
        // ICB: extent_length(4) / logical_block_num(4) / partition_ref_num(2) / impl_use(6)
        bytes[20..24].copy_from_slice(&(SECTOR_SIZE as u32).to_le_bytes());
        bytes[24..28].copy_from_slice(&block.to_le_bytes());
        // implementation use length stays 0
        bytes.extend_from_slice(name);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    }

    /// The name bytes with CS0 compression ID 8.
    fn cs0_ascii(name: &str) -> Vec<u8> {
        let mut bytes = vec![8u8];
        bytes.extend_from_slice(name.as_bytes());
        bytes
    }

    /// Only ordinary items go in the listing.
    ///
    /// **Both `PARENT` and `DELETED` are given a name** — the parent FID in a real image has a
    /// name length of 0, so with an empty name it could not be told whether it was dropped
    /// "because it is empty" or "because it is the parent", and a mutation that removes the flag
    /// check would slip through.
    #[test]
    fn fids_drop_parent_deleted_and_undecodable_names() {
        let mut data = Vec::new();
        data.extend(build_fid(Some(&cs0_ascii("..")), 0x08, 2)); // PARENT
        data.extend(build_fid(Some(&cs0_ascii("gone.txt")), 0x04, 3)); // DELETED
        data.extend(build_fid(Some(&[7u8, b'x']), 0x00, 4)); // unknown compression ID
        data.extend(build_fid(Some(&cs0_ascii("keep.txt")), 0x00, 5));
        data.extend(build_fid(Some(&cs0_ascii("dir")), 0x02, 6)); // DIRECTORY is kept

        let visible = visible_fids(&data);
        assert_eq!(
            visible
                .iter()
                .map(|(name, icb)| (name.as_str(), icb.logical_block_num))
                .collect::<Vec<_>>(),
            vec![("keep.txt", 5), ("dir", 6)]
        );
    }

    /// On hitting a broken FID, nothing after it is read (it cannot be trusted as a sequence).
    #[test]
    fn fids_stop_at_a_broken_descriptor() {
        let mut data = build_fid(Some(&cs0_ascii("first.txt")), 0x00, 5);
        let broken_at = data.len();
        data.extend(build_fid(Some(&cs0_ascii("second.txt")), 0x00, 6));
        // Make the tag identifier something other than a FID
        data[broken_at..broken_at + 2].copy_from_slice(&261u16.to_le_bytes());

        let visible = visible_fids(&data);
        assert_eq!(visible.len(), 1, "reads past the broken FID");
        assert_eq!(visible[0].0, "first.txt");
    }

    // --- Kinds of allocation descriptors (ECMA-167 4/14.14.1.1; review P1 of PR#1865) ---
    //
    // [`gather_allocation`] confines I/O to the single hole of [`BlockReader`], so **the handling
    // of each kind can be looked at directly without building an image**. A real image (made by
    // IMAPI2FS) needs only one recorded extent, so measuring here with a real fixture would never
    // pass through an unrecorded extent or an AED.

    /// A fake image for the checks. Block number → the contents of that block.
    struct FakeBlocks {
        blocks: std::collections::HashMap<u32, Vec<u8>>,
        /// The blocks that were read. Used to check that **an unrecorded extent was not read**.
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

        /// Puts that block in the state "the previous contents remain" (the control for an
        /// unrecorded extent).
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

    /// One short-form allocation descriptor. `kind` is the extent kind (the upper 2 bits).
    fn short_ad(length: u32, block: u32, kind: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(SHORT_AD_SIZE);
        bytes.extend_from_slice(&(length | (kind << 30)).to_le_bytes());
        bytes.extend_from_slice(&block.to_le_bytes());
        bytes
    }

    /// The CRC-ITU of ECMA-167 (polynomial 0x1021, initial value 0). Needed to build an AED in its
    /// real form.
    fn crc16_itu(data: &[u8]) -> u16 {
        let mut crc: u16 = 0;
        for &byte in data {
            let mut x = ((crc >> 8) ^ (byte as u16)) & 0xFF;
            x ^= x >> 4;
            crc = (crc << 8) ^ (x << 12) ^ (x << 5) ^ x;
        }
        crc
    }

    /// The checksum of a descriptor tag. The sum excluding byte 4 (the checksum itself).
    fn tag_checksum(descriptor: &[u8]) -> u8 {
        descriptor[..DescriptorTag::SIZE]
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 4)
            .fold(0u8, |sum, (_, byte)| sum.wrapping_add(*byte))
    }

    /// The two forms `DescriptorCRCLength` can take (UDF 2.60 §2.3.11.1).
    ///
    /// **Passing both is itself the check** — an implementation that passes only the header to
    /// `verify_crc` always rejects [`AedCrc::WholeDescriptor`], but measuring with
    /// [`AedCrc::HeaderOnly`] alone would not show that regression.
    #[derive(Clone, Copy)]
    enum AedCrc {
        /// 8 (only the header without the tag).
        HeaderOnly,
        /// 8 + LengthOfAllocationDescriptors (includes the allocation descriptors).
        WholeDescriptor,
    }

    /// Builds one block of an Allocation Extent Descriptor, in the real form that passes the tag
    /// checks (checksum, CRC, recorded position).
    fn allocation_extent(block: u32, descriptors: &[u8], crc: AedCrc) -> Vec<u8> {
        let mut payload = vec![0u8; ALLOCATION_EXTENT_PAYLOAD_SIZE];
        // The previous AED's position is 0 (the head), then the length of the descriptors that
        // follow.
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

    /// Recorded extents are concatenated in order.
    #[test]
    fn recorded_extents_are_concatenated() {
        let image = FakeBlocks::new()
            .with(10, b"abcd".repeat(SECTOR_SIZE / 4))
            .with(11, b"WXYZ".repeat(SECTOR_SIZE / 4));
        let mut ads = short_ad(4, 10, 0);
        ads.extend(short_ad(3, 11, 0));

        assert_eq!(gather(&ads, 64, &image).unwrap(), b"abcdWXY");
    }

    /// **An unrecorded extent is zeros.** It is not read even if the previous contents remain at
    /// that position — reading it would return a fragment of another file as this file's
    /// contents.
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
                "kind {kind} is read as recorded"
            );
            assert_eq!(
                *image.read.borrow(),
                vec![10],
                "the block of kind {kind} is being read"
            );
        }
    }

    /// An allocation descriptor of `NextExtent` that points at an AED.
    fn next_extent_ad(block: u32, descriptors: &[u8]) -> Vec<u8> {
        short_ad(
            (ALLOCATION_EXTENT_HEADER_SIZE + descriptors.len()) as u32,
            block,
            3,
        )
    }

    /// `NextExtent` points not at contents but at an **Allocation Extent Descriptor**. Read as
    /// contents, it returns the AED's own bytes and also drops the following extents.
    ///
    /// **Pass both forms of `DescriptorCRCLength`** — an implementation that passes only the 8
    /// header bytes to `verify_crc` always rejects a conforming AED whose CRC includes the
    /// allocation descriptors, for "insufficient length" (`verify_crc` returns `false`
    /// unconditionally when `data.len() < crc_length`). Measuring with only one form would not
    /// show that regression.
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

    /// `DescriptorCRCLength` is either 8 or `8 + the descriptor length` (UDF 2.60 §2.3.11.1).
    /// Anything else is not accepted, because the CRC would cover an arbitrary first part only.
    #[test]
    fn an_allocation_extent_with_an_odd_crc_length_is_rejected() {
        let continued = short_ad(3, 11, 0);
        let mut aed = allocation_extent(20, &continued, AedCrc::WholeDescriptor);
        // Replace it with a value that is neither 8 nor 8 + the descriptor length (make the CRC
        // itself correct for that range).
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
            "accepts an AED whose CRC covers a range outside the specification"
        );
    }

    /// An AED whose CRC does not match is not accepted.
    #[test]
    fn an_allocation_extent_with_a_bad_crc_is_rejected() {
        let continued = short_ad(3, 11, 0);
        let mut aed = allocation_extent(20, &continued, AedCrc::WholeDescriptor);
        // Rewrite one byte on the allocation descriptor side. It is in the CRC's range, so the
        // CRC no longer matches.
        aed[ALLOCATION_EXTENT_HEADER_SIZE] ^= 0xFF;

        let image = FakeBlocks::new()
            .with(11, b"WXYZ".repeat(SECTOR_SIZE / 4))
            .with(20, aed);

        assert!(
            gather(&next_extent_ad(20, &continued), 64, &image).is_err(),
            "accepts an AED whose CRC does not match"
        );
    }

    /// A sequence in which an AED points at itself (or at a block already seen) never comes back
    /// if followed.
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
            "keeps following a cyclic AED"
        );
    }

    /// Nothing past the limit is assembled (the contract of `read_entry_bounded`; #1091).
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
            "reads even the block after the limit was reached"
        );
    }

    /// The form where the contents sit directly in the ICB (a small file).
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
        assert!(
            image.read.borrow().is_empty(),
            "reads a block for embedded data"
        );
    }

    /// An unsupported form **is made an error** — it does not silently return different bytes.
    #[test]
    fn extended_allocation_descriptors_are_rejected() {
        let image = FakeBlocks::new();
        let mut reader = image.reader();
        assert!(gather_allocation(&[0u8; 16], AllocationType::Extended, 64, &mut reader).is_err());
    }

    /// Compression ID 8 is 1 byte = 1 code point.
    #[test]
    fn cs0_decodes_eight_bit_names() {
        assert_eq!(decode_cs0(&[8, b'h', b'i']), "hi");
        // U+00E9 (é) falls within the 8-bit range.
        assert_eq!(decode_cs0(&[8, b'c', 0xE9]), "cé");
    }

    /// Compression ID 16 is UTF-16BE. The point here is that **surrogate pairs can be
    /// assembled**; an implementation that feeds one code unit at a time to `char::from_u32` (the
    /// crate's side) fails.
    #[test]
    fn cs0_decodes_surrogate_pairs() {
        let mut data = vec![16u8];
        for unit in "あ😀".encode_utf16() {
            data.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_cs0(&data), "あ😀");
    }

    /// An empty name and an unknown compression ID give an empty string. The caller drops it.
    #[test]
    fn cs0_rejects_unknown_compression() {
        assert_eq!(decode_cs0(&[]), "");
        assert_eq!(decode_cs0(&[7, b'x']), "");
    }

    /// Applying the time zone. Covers both a UTC record (type = 0 / offset = 0) and a local-time
    /// record.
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
        let utc = timestamp_to_system_time(&base).expect("a UTC record can be read");

        // type = 1 (local time), offset = +540 minutes (JST). To point at the same instant, the
        // recorded time must be 9 hours ahead.
        let local = UdfTimestamp {
            type_and_tz: (1 << 12) | 540,
            hour: 20,
            ..base
        };
        assert_eq!(
            timestamp_to_system_time(&local).expect("a local-time record can be read"),
            utc,
            "without applying the offset it is off by 9 hours"
        );
    }

    /// An impossible date is dropped (rejected before the `chrono` conversion fails).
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

    /// A year a `SystemTime` cannot hold is no date, and the last one it can hold is still read
    /// (#3415). A UDF year reaches 65535.
    #[test]
    fn year_past_system_time_is_no_date() {
        let at = |year| UdfTimestamp {
            type_and_tz: 0,
            year,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            centiseconds: 0,
            hundreds_of_microseconds: 0,
            microseconds: 0,
        };
        assert!(timestamp_to_system_time(&at(40000)).is_none());
        assert!(timestamp_to_system_time(&at(30827)).is_some());
    }

    // ── The reader's record (#2088) ─────────────────────────────────────────

    /// **If the reader cannot fully resume while reading a child ICB, it is not skipped as "one
    /// unreadable entry" and `Io` is returned** (#2088). Skipping it would turn a momentary drop
    /// into a listing that lacks that one entry.
    ///
    /// A child ICB can also sit before the directory body, so the failure is injected by **call
    /// count**, not by position — `read_dir` reads the root's ICB (1st), the body (2nd) and the
    /// first child's ICB (3rd), in that order.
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
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        let failure = source.failure();
        let view = UdfView::open_with(SharedSource::new(source), failure).expect("opens as UDF");

        // With the moment just after opening as the baseline, keep failing from the 3rd read (the
        // first child's ICB).
        let base = reads.get();
        for _ in 0..10 {
            scheduler.schedule_read_failure_on_call(base + 3, ERROR_UNEXP_NET_ERR.0 as i32);
        }

        let err = view
            .read_dir(&view.root())
            .map(|entries| entries.len())
            .expect_err("listing returned though the reader keeps failing (child skipped)");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "returned with a class other than Io(59): {err:?}"
        );
        assert_eq!(
            reads.get(),
            base + 3 + 3,
            "the failure was not on the 3rd read (the first child's ICB) — if it failed on the \
             root's ICB or the body, this check does not catch a mutation that skips children"
        );
    }
}
