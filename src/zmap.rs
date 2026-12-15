// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The map of a compressed file: its logical clusters (the "lclusters" of the
//! format), each a plain extent, the head of a compressed extent, or a
//! non-head that points back to its head. Two index layouts exist: the full
//! one (8 bytes per lcluster) and the compact one (2 or 4 bytes per lcluster
//! in packs that share a base block address).

use std::sync::Mutex;

use atlas_fs_core::error::Result;

use crate::format::{Inode, invalid, le16, le32, other, out_of_range};
use crate::read::Inner;

/// `h_advise` bits.
const ADVISE_COMPACTED_2B: u16 = 0x1;
const ADVISE_BIG_PCLUSTER_1: u16 = 0x2;
const ADVISE_BIG_PCLUSTER_2: u16 = 0x4;
pub(crate) const ADVISE_INLINE_PCLUSTER: u16 = 0x8;
pub(crate) const ADVISE_INTERLACED_PCLUSTER: u16 = 0x10;
pub(crate) const ADVISE_FRAGMENT_PCLUSTER: u16 = 0x20;

/// Bit of a non-head's value that says it carries the compressed block count.
const CBLKCNT: u32 = 1 << 11;
/// The same flag in a full-layout index entry.
const CBLKCNT_FULL: u32 = 1 << 15;

/// The largest decompressed extent held in memory at once.
pub(crate) const MAX_EXTENT: u64 = 64 << 20;
/// The most compressed blocks read for one extent.
const MAX_CBLKS: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Plain,
    Head1,
    NonHead,
    Head2,
}

/// One logical cluster.
#[derive(Debug, Clone, Copy)]
struct LCluster {
    kind: Kind,
    /// Where in the lcluster a head's data starts.
    clusterofs: u64,
    /// For a non-head, how far back its head is.
    delta0: u64,
    /// For a non-head, the compressed block count it carries.
    cblks: Option<u64>,
    /// For a head, the first block of its compressed data.
    pblk: u64,
}

/// A run of one file's content stored the same way.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ZExtent {
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) kind: Kind,
    pub(crate) pblk: u64,
    pub(crate) cblks: u64,
    pub(crate) clusterofs: u64,
    /// The last extent, kept in the packed inode.
    pub(crate) fragment: bool,
    /// The last extent, kept inline after the index.
    pub(crate) inline: bool,
}

pub(crate) struct ZMap {
    pub(crate) advise: u16,
    /// Algorithms of the first and second head type.
    pub(crate) algs: [u8; 2],
    lbits: u32,
    compact: bool,
    big: bool,
    total: u64,
    /// Where the index entries start.
    index: u64,
    /// Compact layout: lclusters in the leading 4-byte packs, and in the 2-byte packs.
    init_4b: u64,
    n_2b: u64,
    size: u64,
    /// `h_fragmentoff`: where the fragment starts in the packed inode.
    pub(crate) frag_off: u32,
    /// `h_idata_size`: bytes of the inline cluster after the index.
    pub(crate) idata_size: u16,
    /// The whole file is a fragment of the packed inode.
    pub(crate) frag_whole: bool,
    /// Where the index ends (an inline cluster follows).
    pub(crate) index_end: u64,
    /// The pack read last (position and bytes).
    cache: Mutex<Option<(u64, Vec<u8>)>>,
}

impl ZMap {
    pub(crate) fn load(inner: &Inner, inode: &Inode, compact: bool) -> Result<Self> {
        let end = inode.body_pos();
        let hdr = end.checked_add(7).map_or(end, |v| v & !7);
        let h = inner.read(hdr, 8)?;
        let advise = le16(&h, 4);
        let algtype = h.get(6).copied().unwrap_or(0);
        let clusterbits = h.get(7).copied().unwrap_or(0);
        let lbits = inner
            .sb
            .block_bits
            .saturating_add(u32::from(clusterbits & 7));
        if lbits > 24 {
            return Err(invalid(hdr, "lcluster bits", u64::from(lbits)));
        }
        let frag_whole = clusterbits & 0x80 != 0;
        let total = if frag_whole {
            0
        } else {
            inode.size.div_ceil(1u64 << lbits)
        };
        let big = advise & (ADVISE_BIG_PCLUSTER_1 | ADVISE_BIG_PCLUSTER_2) != 0;
        let (index, init_4b, n_2b) = if compact {
            let base = hdr.saturating_add(8);
            if lbits > 14 {
                return Err(invalid(hdr, "lcluster bits", u64::from(lbits)));
            }
            let slots = 32u64.saturating_sub(base % 32) / 4;
            let init = slots & 7;
            let n_2b = if advise & ADVISE_COMPACTED_2B != 0 && init < total {
                total.saturating_sub(init) & !15
            } else {
                0
            };
            (base, init.min(total), n_2b)
        } else {
            (hdr.saturating_add(16), 0, 0)
        };
        // The whole index must lie inside the image.
        let index_len = if compact {
            // The 4-byte packs hold two lclusters each, the last one padded.
            init_4b
                .div_ceil(2)
                .saturating_mul(8)
                .saturating_add(n_2b.saturating_mul(2))
                .saturating_add(
                    total
                        .saturating_sub(init_4b)
                        .saturating_sub(n_2b)
                        .div_ceil(2)
                        .saturating_mul(8),
                )
        } else {
            total.saturating_mul(8)
        };
        let index_end = index.saturating_add(index_len);
        if index_end > inner.source.len() {
            return Err(out_of_range(
                hdr,
                "compression index end",
                index_end,
                "image size",
                inner.source.len(),
            ));
        }
        Ok(Self {
            advise,
            algs: [algtype & 15, algtype >> 4],
            lbits,
            compact,
            big,
            total,
            index,
            init_4b,
            n_2b,
            size: inode.size,
            frag_off: le32(&h, 0),
            idata_size: le16(&h, 2),
            frag_whole,
            index_end,
            cache: Mutex::new(None),
        })
    }

    fn read_cached(&self, inner: &Inner, at: u64, len: usize) -> Result<Vec<u8>> {
        if let Ok(guard) = self.cache.lock()
            && let Some((pos, bytes)) = guard.as_ref()
            && *pos == at
            && bytes.len() == len
        {
            return Ok(bytes.clone());
        }
        let bytes = inner.read(at, len)?;
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some((at, bytes.clone()));
        }
        Ok(bytes)
    }

    fn lcluster(&self, inner: &Inner, lcn: u64) -> Result<LCluster> {
        if lcn >= self.total {
            return Err(invalid(self.index, "lcluster number", lcn));
        }
        if self.compact {
            self.compact_lcluster(inner, lcn)
        } else {
            self.full_lcluster(inner, lcn)
        }
    }

    fn full_lcluster(&self, inner: &Inner, lcn: u64) -> Result<LCluster> {
        let at = self.index.saturating_add(lcn.saturating_mul(8));
        let b = self.read_cached(inner, at & !31, 32)?;
        let o = usize::try_from(at & 31).unwrap_or(0);
        let kind = kind_of(le16(&b, o) & 3);
        let clusterofs = u64::from(le16(&b, o.saturating_add(2)));
        let word = le32(&b, o.saturating_add(4));
        if kind == Kind::NonHead {
            let d0 = u32::from(le16(&b, o.saturating_add(4)));
            let (delta0, cblks) = if d0 & CBLKCNT_FULL != 0 {
                (1, Some(u64::from(d0 & !CBLKCNT_FULL)))
            } else {
                (u64::from(d0), None)
            };
            Ok(LCluster {
                kind,
                clusterofs,
                delta0,
                cblks,
                pblk: 0,
            })
        } else {
            Ok(LCluster {
                kind,
                clusterofs,
                delta0: 0,
                cblks: None,
                pblk: u64::from(word),
            })
        }
    }

    /// The raw (type, value) of lcluster `lcn` in its pack, with the pack's
    /// position, its entry count and the index of `lcn` inside it.
    fn raw_entry(&self, inner: &Inner, lcn: u64) -> Result<(Kind, u32, Pack)> {
        let pack = self.pack_of(lcn);
        let b = self.read_cached(inner, pack.pos, pack.bytes)?;
        let (kind, value) = pack.entry(&b, pack.index);
        Ok((kind, value, pack))
    }

    fn compact_lcluster(&self, inner: &Inner, lcn: u64) -> Result<LCluster> {
        let (kind, value, pack) = self.raw_entry(inner, lcn)?;
        if kind == Kind::NonHead {
            if value & CBLKCNT != 0 {
                return Ok(LCluster {
                    kind,
                    clusterofs: 0,
                    delta0: 1,
                    cblks: Some(u64::from(value & !CBLKCNT)),
                    pblk: 0,
                });
            }
            let delta0 = if pack.index.saturating_add(1) != pack.vcnt {
                u64::from(value)
            } else {
                // The last entry of a pack holds the distance forward; the
                // distance back is the previous entry's plus one.
                let prev = lcn
                    .checked_sub(1)
                    .ok_or_else(|| invalid(self.index, "lcluster", lcn))?;
                let (pk, pv, _) = self.raw_entry(inner, prev)?;
                let back = match pk {
                    Kind::NonHead if pv & CBLKCNT != 0 => 1,
                    Kind::NonHead => u64::from(pv),
                    _ => 0,
                };
                back.saturating_add(1)
            };
            return Ok(LCluster {
                kind,
                clusterofs: 0,
                delta0,
                cblks: None,
                pblk: 0,
            });
        }
        // A head: its block is the pack's base plus what the earlier heads of
        // the pack take (one block each, or their compressed block counts in a
        // file with big clusters).
        let b = self.read_cached(inner, pack.pos, pack.bytes)?;
        let base = u64::from(le32(&b, pack.bytes.saturating_sub(4)));
        let mut nblk: u64 = u64::from(!self.big);
        if self.big {
            // The writer counts a head's blocks when it reaches the lcluster
            // after the head, so a pack that starts with that lcluster has
            // not counted the blocks of the head before it yet.
            let (k0, v0) = pack.entry(&b, 0);
            if k0 == Kind::NonHead && v0 & CBLKCNT != 0 {
                nblk = nblk.saturating_add(u64::from(v0 & !CBLKCNT));
            }
        }
        let mut j = 0usize;
        while j < pack.index {
            let (k, _) = pack.entry(&b, j);
            if k != Kind::NonHead {
                let mut cb = 1;
                let (nk, nv) = pack.entry(&b, j.saturating_add(1));
                if self.big && nk == Kind::NonHead && nv & CBLKCNT != 0 {
                    cb = u64::from(nv & !CBLKCNT);
                }
                nblk = nblk.saturating_add(cb);
            }
            j = j.saturating_add(1);
        }
        Ok(LCluster {
            kind,
            clusterofs: u64::from(value),
            delta0: 0,
            cblks: None,
            pblk: base.saturating_add(nblk),
        })
    }

    fn pack_of(&self, lcn: u64) -> Pack {
        let two_end = self.init_4b.saturating_add(self.n_2b);
        if lcn < self.init_4b {
            Pack::new(
                self.index.saturating_add((lcn / 2).saturating_mul(8)),
                2,
                (lcn % 2) as usize,
                self.lbits,
            )
        } else if lcn < two_end {
            let r = lcn.saturating_sub(self.init_4b);
            Pack::new(
                self.index
                    .saturating_add(self.init_4b.saturating_mul(4))
                    .saturating_add((r / 16).saturating_mul(32)),
                16,
                (r % 16) as usize,
                self.lbits,
            )
        } else {
            let r = lcn.saturating_sub(two_end);
            Pack::new(
                self.index
                    .saturating_add(self.init_4b.saturating_mul(4))
                    .saturating_add(self.n_2b.saturating_mul(2))
                    .saturating_add((r / 2).saturating_mul(8)),
                2,
                (r % 2) as usize,
                self.lbits,
            )
        }
    }

    /// The extent that holds byte `pos` of the file.
    pub(crate) fn find(&self, inner: &Inner, pos: u64) -> Result<ZExtent> {
        let lcn = pos >> self.lbits;
        let here = self.lcluster(inner, lcn)?;
        let head_lcn = match here.kind {
            Kind::NonHead => lcn
                .checked_sub(here.delta0)
                .filter(|_| here.delta0 > 0)
                .ok_or_else(|| invalid(self.index, "non-head distance", here.delta0))?,
            _ if (pos & self.lcluster_size().saturating_sub(1)) >= here.clusterofs => lcn,
            _ => {
                let prev = lcn
                    .checked_sub(1)
                    .ok_or_else(|| other(self.index, "first lcluster starts late"))?;
                let p = self.lcluster(inner, prev)?;
                if p.kind == Kind::NonHead {
                    prev.checked_sub(p.delta0)
                        .filter(|_| p.delta0 > 0)
                        .ok_or_else(|| invalid(self.index, "non-head distance", p.delta0))?
                } else {
                    prev
                }
            }
        };
        let head = self.lcluster(inner, head_lcn)?;
        if head.kind == Kind::NonHead {
            return Err(other(self.index, "extent head is not a head"));
        }
        let start = (head_lcn << self.lbits).saturating_add(head.clusterofs);
        let mut cblks = 1;
        let mut n = head_lcn.saturating_add(1);
        if n < self.total {
            let first = self.lcluster(inner, n)?;
            if first.kind == Kind::NonHead
                && let Some(c) = first.cblks
            {
                cblks = c;
            }
        }
        let limit = start.saturating_add(MAX_EXTENT);
        let end = loop {
            if n >= self.total {
                break self.size;
            }
            if n << self.lbits > limit {
                return Err(out_of_range(
                    self.index,
                    "extent length",
                    n << self.lbits,
                    "extent limit",
                    MAX_EXTENT,
                ));
            }
            let l = self.lcluster(inner, n)?;
            if l.kind != Kind::NonHead {
                break (n << self.lbits).saturating_add(l.clusterofs);
            }
            n = n.saturating_add(1);
        };
        if end <= start || end > self.size || pos < start || pos >= end {
            return Err(other(self.index, "extent does not hold its offset"));
        }
        if end.saturating_sub(start) > MAX_EXTENT || cblks == 0 || cblks > MAX_CBLKS {
            return Err(out_of_range(
                self.index,
                "extent length",
                end.saturating_sub(start),
                "extent limit",
                MAX_EXTENT,
            ));
        }
        Ok(ZExtent {
            start,
            end,
            kind: head.kind,
            pblk: head.pblk,
            cblks,
            clusterofs: head.clusterofs,
            fragment: end == self.size && self.advise & ADVISE_FRAGMENT_PCLUSTER != 0,
            inline: end == self.size && self.advise & ADVISE_INLINE_PCLUSTER != 0,
        })
    }
}

fn kind_of(bits: u16) -> Kind {
    match bits & 3 {
        0 => Kind::Plain,
        1 => Kind::Head1,
        2 => Kind::NonHead,
        _ => Kind::Head2,
    }
}

/// A pack of compact index entries and the entry wanted in it.
struct Pack {
    pos: u64,
    /// Entries in the pack: 2 (8 bytes) or 16 (32 bytes).
    vcnt: usize,
    index: usize,
    bytes: usize,
    encode_bits: usize,
    /// Bits of an entry's value; the type follows.
    value_bits: u32,
}

impl Pack {
    fn new(pos: u64, vcnt: usize, index: usize, lbits: u32) -> Self {
        let bytes = if vcnt == 2 { 8 } else { 32 };
        Self {
            pos,
            vcnt,
            index,
            bytes,
            encode_bits: if vcnt == 2 { 16 } else { 14 },
            value_bits: lbits.max(12),
        }
    }

    /// Entry `i` of the pack held in `b`: its type and value.
    fn entry(&self, b: &[u8], i: usize) -> (Kind, u32) {
        let bit = i.saturating_mul(self.encode_bits);
        let byte = bit / 8;
        let shift = bit % 8;
        let v = le32(b, byte) >> shift;
        let mask = 1u32
            .checked_shl(self.value_bits)
            .unwrap_or(0)
            .wrapping_sub(1);
        let ty = (v >> self.value_bits) & 3;
        (kind_of(u16::try_from(ty).unwrap_or(0)), v & mask)
    }
}

impl ZMap {
    /// The size of a logical cluster in bytes.
    pub(crate) fn lcluster_size(&self) -> u64 {
        crate::format::pow2(self.lbits)
    }
}
