// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The on-disk structures: the superblock and the two inode forms.

use atlas_fs_core::error::{CorruptKind, Corruption, Error, Location, Result};

pub(crate) const STRUCTURE: &str = "erofs";
pub(crate) const MAGIC: u32 = 0xE0F5_E1E2;
/// The superblock sits 1 KiB into the image.
pub(crate) const SB_OFFSET: u64 = 1024;
pub(crate) const SB_LEN: usize = 128;
/// An inode number counts 32-byte slots from the metadata start.
pub(crate) const SLOT: u64 = 32;

/// Incompatible features this reader understands. Anything else is refused.
pub(crate) const INCOMPAT_ZERO_PADDING: u32 = 0x1;
pub(crate) const INCOMPAT_COMPR_CFGS: u32 = 0x2;
pub(crate) const INCOMPAT_CHUNKED_FILE: u32 = 0x4;
pub(crate) const INCOMPAT_DEVICE_TABLE: u32 = 0x8;
pub(crate) const INCOMPAT_ZTAILPACKING: u32 = 0x10;
pub(crate) const INCOMPAT_FRAGMENTS: u32 = 0x20;
pub(crate) const INCOMPAT_XATTR_PREFIXES: u32 = 0x40;
pub(crate) const INCOMPAT_KNOWN: u32 = INCOMPAT_ZERO_PADDING
    | INCOMPAT_COMPR_CFGS
    | INCOMPAT_CHUNKED_FILE
    | INCOMPAT_DEVICE_TABLE
    | INCOMPAT_ZTAILPACKING
    | INCOMPAT_FRAGMENTS
    | INCOMPAT_XATTR_PREFIXES;

pub(crate) fn corrupt(location: Location, kind: CorruptKind) -> Error {
    Corruption::new(STRUCTURE, location, kind).into()
}

pub(crate) fn invalid(at: u64, field: &'static str, value: u64) -> Error {
    corrupt(
        Location::Byte(at),
        CorruptKind::InvalidValue { field, value },
    )
}

pub(crate) fn out_of_range(
    at: u64,
    field: &'static str,
    value: u64,
    limit_name: &'static str,
    limit: u64,
) -> Error {
    corrupt(
        Location::Byte(at),
        CorruptKind::OutOfRange {
            field,
            value,
            limit_name,
            limit,
        },
    )
}

pub(crate) fn other(at: u64, what: &'static str) -> Error {
    corrupt(Location::Byte(at), CorruptKind::Other(what))
}

/// `N` bytes of `b` from `at`; zeros when `b` is too short (callers check lengths first).
fn arr<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    b.get(at..)
        .and_then(|s| s.first_chunk::<N>())
        .copied()
        .unwrap_or([0; N])
}

pub(crate) fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(arr(b, at))
}
pub(crate) fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(arr(b, at))
}
pub(crate) fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(arr(b, at))
}

/// The superblock.
#[derive(Debug, Clone)]
pub(crate) struct Super {
    pub(crate) feature_compat: u32,
    pub(crate) feature_incompat: u32,
    pub(crate) block_bits: u32,
    pub(crate) block_size: u64,
    pub(crate) root_nid: u64,
    pub(crate) inos: u64,
    pub(crate) build_time: u64,
    pub(crate) build_nsec: u32,
    pub(crate) blocks: u64,
    pub(crate) meta_blkaddr: u64,
    pub(crate) xattr_blkaddr: u64,
    pub(crate) uuid: [u8; 16],
    pub(crate) name: String,
    pub(crate) dir_block_bits: u32,
    pub(crate) packed_nid: u64,
}

impl Super {
    pub(crate) fn parse(b: &[u8]) -> Result<Self> {
        let at = SB_OFFSET;
        let magic = le32(b, 0);
        if magic != MAGIC {
            return Err(corrupt(
                Location::Byte(at),
                CorruptKind::BadSignature {
                    expected: u64::from(MAGIC),
                    found: u64::from(magic),
                },
            ));
        }
        let feature_incompat = le32(b, 80);
        let unknown = feature_incompat & !INCOMPAT_KNOWN;
        if unknown != 0 {
            return Err(Error::Unsupported(
                format!("EROFS incompatible features {unknown:#x}").into(),
            ));
        }
        let block_bits = u32::from(b.get(12).copied().unwrap_or(0));
        if !(9..=16).contains(&block_bits) {
            return Err(invalid(at, "block size bits", u64::from(block_bits)));
        }
        let dir_block_bits = u32::from(b.get(90).copied().unwrap_or(0));
        if dir_block_bits > 8 {
            return Err(invalid(
                at,
                "directory block bits",
                u64::from(dir_block_bits),
            ));
        }
        let raw_name = b.get(64..80).unwrap_or(&[]);
        let name_end = raw_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(raw_name.len());
        Ok(Self {
            feature_compat: le32(b, 8),
            feature_incompat,
            block_bits,
            block_size: 1u64.checked_shl(block_bits).unwrap_or(4096),
            root_nid: u64::from(le16(b, 14)),
            inos: le64(b, 16),
            build_time: le64(b, 24),
            build_nsec: le32(b, 32),
            blocks: u64::from(le32(b, 36)),
            meta_blkaddr: u64::from(le32(b, 40)),
            xattr_blkaddr: u64::from(le32(b, 44)),
            uuid: arr(b, 48),
            name: String::from_utf8_lossy(raw_name.get(..name_end).unwrap_or(&[])).into_owned(),
            dir_block_bits,
            packed_nid: le64(b, 96),
        })
    }

    /// The bytes of one directory block.
    pub(crate) fn dir_block_size(&self) -> u64 {
        self.block_size
            .checked_shl(self.dir_block_bits)
            .unwrap_or(self.block_size)
    }
}

/// How an inode's data is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    FlatPlain,
    CompressedFull,
    FlatInline,
    CompressedCompact,
    ChunkBased,
}

/// An inode, compact or extended.
#[derive(Debug, Clone)]
pub(crate) struct Inode {
    /// Where the inode starts, in bytes.
    pub(crate) pos: u64,
    /// The size of the inode record: 32 or 64.
    pub(crate) isize: u64,
    pub(crate) layout: Layout,
    pub(crate) xattr_icount: u16,
    pub(crate) mode: u16,
    pub(crate) size: u64,
    /// The union of block address, device number, compressed block count and chunk info.
    pub(crate) iu: u32,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) mtime: Option<(u64, u32)>,
}

pub(crate) const S_IFMT: u16 = 0xf000;
pub(crate) const S_IFDIR: u16 = 0x4000;
pub(crate) const S_IFREG: u16 = 0x8000;
pub(crate) const S_IFLNK: u16 = 0xa000;

impl Inode {
    /// Parses an inode from `b` (at least 32 bytes, 64 when extended) found at `pos`.
    pub(crate) fn parse(pos: u64, b: &[u8], sb: &Super) -> Result<Self> {
        let format = le16(b, 0);
        let extended = format & 1 != 0;
        let layout = match (format >> 1) & 7 {
            0 => Layout::FlatPlain,
            1 => Layout::CompressedFull,
            2 => Layout::FlatInline,
            3 => Layout::CompressedCompact,
            4 => Layout::ChunkBased,
            other => return Err(invalid(pos, "inode data layout", u64::from(other))),
        };
        let mode = le16(b, 4);
        let xattr_icount = le16(b, 2);
        if extended {
            if b.len() < 64 {
                return Err(corrupt(
                    Location::Byte(pos),
                    CorruptKind::Truncated {
                        needed: 64,
                        available: u64::try_from(b.len()).unwrap_or(0),
                    },
                ));
            }
            Ok(Self {
                pos,
                isize: 64,
                layout,
                xattr_icount,
                mode,
                size: le64(b, 8),
                iu: le32(b, 16),
                uid: le32(b, 24),
                gid: le32(b, 28),
                mtime: Some((le64(b, 32), le32(b, 40))),
            })
        } else {
            Ok(Self {
                pos,
                isize: 32,
                layout,
                xattr_icount,
                mode,
                size: u64::from(le32(b, 8)),
                iu: le32(b, 16),
                uid: u32::from(le16(b, 24)),
                gid: u32::from(le16(b, 26)),
                mtime: if sb.feature_compat & 2 != 0 {
                    Some((sb.build_time, sb.build_nsec))
                } else {
                    None
                },
            })
        }
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }
    pub(crate) fn is_file(&self) -> bool {
        self.mode & S_IFMT == S_IFREG
    }
    pub(crate) fn is_link(&self) -> bool {
        self.mode & S_IFMT == S_IFLNK
    }

    /// The bytes of the extended-attribute body after the inode.
    pub(crate) fn xattr_isize(&self) -> u64 {
        match self.xattr_icount {
            0 => 0,
            n => 12u64.saturating_add(u64::from(n.saturating_sub(1)).saturating_mul(4)),
        }
    }

    /// Where the data that follows the inode and its xattrs starts.
    pub(crate) fn body_pos(&self) -> u64 {
        self.pos
            .saturating_add(self.isize)
            .saturating_add(self.xattr_isize())
    }
}

/// `a / b`, 0 when `b` is 0.
pub(crate) fn div(a: u64, b: u64) -> u64 {
    a.checked_div(b).unwrap_or(0)
}

/// `a` rounded down to a multiple of `b`.
pub(crate) fn round_down(a: u64, b: u64) -> u64 {
    div(a, b).saturating_mul(b)
}

/// `a` rounded up to a multiple of `n`, a power of two.
pub(crate) fn align_up(a: u64, n: u64) -> u64 {
    let mask = n.saturating_sub(1);
    a.checked_add(mask).map_or(a, |v| v & !mask)
}

/// `2^bits`, 0 when it does not fit.
pub(crate) fn pow2(bits: u32) -> u64 {
    1u64.checked_shl(bits).unwrap_or(0)
}
