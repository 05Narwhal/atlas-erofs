// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The reader: a mounted image as an `atlas-fs-core` file system.

use std::sync::{Arc, Mutex};

use atlas_fs_core::error::{CorruptKind, Error, Location, Result};
use atlas_fs_core::fs::{
    DirBatch, DirEntry, DirProgress, DirStream, EntryFlags, Extent, FileSystem, Metadata, NodeId,
    NodeKind, Owner, Stream, Timestamp, VolumeInfo, XattrInfo,
};
use atlas_fs_core::io::block::{BlockSource, check_range};

use crate::comp;
use crate::format::{
    INCOMPAT_FRAGMENTS, INCOMPAT_ZERO_PADDING, Inode, Layout, SB_LEN, SB_OFFSET, SLOT, Super,
    align_up, corrupt, div, invalid, le16, le32, le64, other, out_of_range, pow2, round_down,
};
use crate::zmap::{ADVISE_INTERLACED_PCLUSTER, Kind, ZExtent, ZMap};

/// The longest symbolic link target read.
const MAX_LINK: u64 = 65_535;
/// The longest name in a directory.
const MAX_NAME: usize = 255;
/// The most entries `extents` walks.
const MAX_EXTENT_RUNS: u32 = 1 << 20;
/// A hole in a chunk table.
const NULL_ADDR: u32 = 0xFFFF_FFFF;

/// A mounted EROFS image.
pub struct Erofs {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) source: Arc<dyn BlockSource>,
    pub(crate) sb: Super,
    pub(crate) len: u64,
}

/// Mounts `source` as an EROFS image.
pub fn mount(source: Arc<dyn BlockSource>) -> Result<Erofs> {
    let len = source.len();
    let need = SB_OFFSET.saturating_add(SB_LEN as u64);
    if len < need {
        return Err(corrupt(
            Location::Byte(SB_OFFSET),
            CorruptKind::Truncated {
                needed: need,
                available: len,
            },
        ));
    }
    let mut head = [0u8; SB_LEN];
    source.read_at(SB_OFFSET, &mut head)?;
    let sb = Super::parse(&head)?;
    let inner = Arc::new(Inner { source, sb, len });
    let fs = Erofs { inner };
    let root = fs.inner.inode(fs.inner.sb.root_nid)?;
    if !root.is_dir() {
        return Err(invalid(root.pos, "root mode", u64::from(root.mode)));
    }
    Ok(fs)
}

impl Inner {
    pub(crate) fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
        check_range(at, len, self.len)?;
        let mut buf = vec![0u8; len];
        self.source.read_at(at, &mut buf)?;
        Ok(buf)
    }

    pub(crate) fn inode(&self, nid: u64) -> Result<Inode> {
        let pos = self
            .sb
            .meta_blkaddr
            .checked_mul(self.sb.block_size)
            .and_then(|m| nid.checked_mul(SLOT).and_then(|n| m.checked_add(n)))
            .ok_or(Error::NotFound { node: nid })?;
        let avail = self.len.saturating_sub(pos);
        if avail < 32 {
            return Err(Error::NotFound { node: nid });
        }
        let want = usize::try_from(avail.min(64)).unwrap_or(32);
        let b = self.read(pos, want)?;
        Inode::parse(pos, &b, &self.sb)
    }

    fn file(self: &Arc<Self>, inode: &Inode) -> Result<FileData> {
        FileData::new(Arc::clone(self), inode.clone())
    }

    /// The xattr entries of `inode`: name, and where the value is.
    fn xattr_entries(&self, inode: &Inode) -> Result<Vec<XEntry>> {
        let total = inode.xattr_isize();
        let mut out = Vec::new();
        if total == 0 {
            return Ok(out);
        }
        let body = inode.pos.saturating_add(inode.isize);
        let raw = self.read(body, usize::try_from(total).unwrap_or(0))?;
        let shared = usize::from(raw.get(8).copied().unwrap_or(0));
        let inline_at = 12usize.saturating_add(shared.saturating_mul(4));
        if inline_at > raw.len() {
            return Err(out_of_range(
                body,
                "shared xattr count",
                shared as u64,
                "xattr body",
                total,
            ));
        }
        for k in 0..shared {
            let id = u64::from(le32(&raw, 12usize.saturating_add(k.saturating_mul(4))));
            let at = self
                .sb
                .xattr_blkaddr
                .saturating_mul(self.sb.block_size)
                .saturating_add(id.saturating_mul(4));
            let head = self.read(at, 4)?;
            out.push(self.xattr_at(at, &head)?);
        }
        let mut pos = inline_at;
        while pos.saturating_add(4) <= raw.len() {
            let at = body.saturating_add(pos as u64);
            let e = self.xattr_at(at, raw.get(pos..).unwrap_or(&[]))?;
            let size = 4u64
                .saturating_add(u64::from(e.name_len))
                .saturating_add(u64::from(e.value_len));
            let step = usize::try_from(size.saturating_add(3) & !3).unwrap_or(usize::MAX);
            if pos.saturating_add(step) > raw.len() {
                return Err(out_of_range(
                    at,
                    "xattr entry end",
                    pos.saturating_add(step) as u64,
                    "xattr body",
                    raw.len() as u64,
                ));
            }
            out.push(e);
            pos = pos.saturating_add(step);
        }
        Ok(out)
    }

    /// Decodes the entry whose header is the first 4 bytes of `head` and starts at image offset `at`.
    fn xattr_at(&self, at: u64, head: &[u8]) -> Result<XEntry> {
        let name_len = head.first().copied().unwrap_or(0);
        let index = head.get(1).copied().unwrap_or(0);
        let value_len = le16(head, 2);
        let mut raw_name = vec![0u8; usize::from(name_len)];
        check_range(at.saturating_add(4), raw_name.len(), self.len)?;
        self.source.read_at(at.saturating_add(4), &mut raw_name)?;
        let prefix = match index {
            1 => "user.",
            2 => "system.posix_acl_access",
            3 => "system.posix_acl_default",
            4 => "trusted.",
            5 => "lustre.",
            6 => "security.",
            _ => "",
        };
        let mut name = String::from(prefix);
        if index & 0x80 != 0 || index > 6 {
            name = format!("(prefix {index}).");
        }
        name.push_str(&String::from_utf8_lossy(&raw_name));
        Ok(XEntry {
            name,
            name_len,
            value_at: at.saturating_add(4).saturating_add(u64::from(name_len)),
            value_len,
        })
    }
}

struct XEntry {
    name: String,
    name_len: u8,
    value_at: u64,
    value_len: u16,
}

/// A decompressed extent: where it starts in the file, and its bytes.
type Cached = Arc<(u64, Vec<u8>)>;

/// The data of one inode as a readable source.
pub(crate) struct FileData {
    inner: Arc<Inner>,
    inode: Inode,
    z: Option<ZMap>,
    cache: Mutex<Option<Cached>>,
    /// The packed inode, opened when a fragment needs it.
    packed: Mutex<Option<Arc<FileData>>>,
    /// This is the packed inode itself: its own data must not point into fragments (a loop).
    is_packed: bool,
}

impl FileData {
    fn new(inner: Arc<Inner>, inode: Inode) -> Result<Self> {
        let z = match inode.layout {
            Layout::CompressedFull | Layout::CompressedCompact if inode.size > 0 => {
                if inode.xattr_isize() > 0 && inode.size == 0 {
                    None
                } else {
                    Some(ZMap::load(
                        &inner,
                        &inode,
                        inode.layout == Layout::CompressedCompact,
                    )?)
                }
            }
            _ => None,
        };
        Ok(Self {
            inner,
            inode,
            z,
            cache: Mutex::new(None),
            packed: Mutex::new(None),
            is_packed: false,
        })
    }

    fn bs(&self) -> u64 {
        self.inner.sb.block_size
    }

    fn raw(&self, at: u64, buf: &mut [u8]) -> Result<()> {
        check_range(at, buf.len(), self.inner.len)?;
        self.inner.source.read_at(at, buf)
    }

    fn block_addr(&self, blk: u64, within: u64) -> Result<u64> {
        blk.checked_mul(self.bs())
            .and_then(|b| b.checked_add(within))
            .ok_or_else(|| other(self.inode.pos, "block address overflows"))
    }

    /// Reads part of the file that lies in one contiguous stored run.
    fn read_flat(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let inode = &self.inode;
        let bs = self.bs();
        let full = if inode.layout == Layout::FlatInline {
            round_down(inode.size, bs)
        } else {
            inode.size
        };
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset.saturating_add(done as u64);
            let remaining = buf.len().saturating_sub(done);
            let (at, n) = if pos < full {
                let n = usize::try_from(full.saturating_sub(pos))
                    .unwrap_or(usize::MAX)
                    .min(remaining);
                (self.block_addr(u64::from(inode.iu), pos)?, n)
            } else {
                // The tail kept in the metadata block after the inode.
                let tail = pos.saturating_sub(full);
                let at = inode.body_pos().saturating_add(tail);
                let end_of_tail = inode
                    .body_pos()
                    .saturating_add(inode.size.saturating_sub(full));
                if div(at, bs) != div(inode.pos, bs)
                    || div(end_of_tail.saturating_sub(1), bs) != div(inode.pos, bs)
                {
                    return Err(other(inode.pos, "inline tail crosses its block"));
                }
                (at, remaining)
            };
            let dst = buf
                .get_mut(done..done.saturating_add(n))
                .ok_or(Error::InvalidCursor)?;
            self.raw(at, dst)?;
            done = done.saturating_add(n);
        }
        Ok(())
    }

    fn read_chunked(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let inode = &self.inode;
        let format = inode.iu & 0xFFFF;
        let chunk_bits = (format & 0x1F).saturating_add(self.inner.sb.block_bits);
        if chunk_bits > 40 {
            return Err(invalid(inode.pos, "chunk bits", u64::from(chunk_bits)));
        }
        let indexes = format & 0x20 != 0;
        let entry = if indexes { 8u64 } else { 4 };
        let table = align_up(inode.body_pos(), entry);
        let chunk = pow2(chunk_bits);
        let count = inode.size.div_ceil(chunk);
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset.saturating_add(done as u64);
            let index = pos.checked_shr(chunk_bits).unwrap_or(0);
            let within = pos & chunk.saturating_sub(1);
            let n = usize::try_from(chunk.saturating_sub(within))
                .unwrap_or(usize::MAX)
                .min(buf.len().saturating_sub(done));
            if index >= count {
                return Err(invalid(inode.pos, "chunk index", index));
            }
            let at = table.saturating_add(index.saturating_mul(entry));
            let e = self.inner.read(at, usize::try_from(entry).unwrap_or(4))?;
            let (device, blk) = if indexes {
                (le16(&e, 2), le32(&e, 4))
            } else {
                (0, le32(&e, 0))
            };
            let dst = buf
                .get_mut(done..done.saturating_add(n))
                .ok_or(Error::InvalidCursor)?;
            if blk == NULL_ADDR {
                dst.fill(0);
            } else {
                if device != 0 {
                    return Err(Error::Unsupported("EROFS multi-device images".into()));
                }
                self.raw(self.block_addr(u64::from(blk), within)?, dst)?;
            }
            done = done.saturating_add(n);
        }
        Ok(())
    }

    /// The decompressed bytes of the extent.
    fn extent_bytes(&self, z: &ZMap, e: &ZExtent) -> Result<Cached> {
        if let Ok(guard) = self.cache.lock()
            && let Some(c) = guard.as_ref()
            && c.0 == e.start
            && c.1.len() as u64 == e.end.saturating_sub(e.start)
        {
            return Ok(Arc::clone(c));
        }
        let len = usize::try_from(e.end.saturating_sub(e.start)).unwrap_or(usize::MAX);
        // An inline cluster is kept in the metadata block, right after the index.
        let (at, stored) = if e.inline {
            let n = u64::from(z.idata_size);
            let end = z.index_end.saturating_add(n);
            if n == 0 || div(z.index_end, self.bs()) != div(end.saturating_sub(1), self.bs()) {
                return Err(other(z.index_end, "inline cluster crosses its block"));
            }
            (z.index_end, n)
        } else {
            (
                self.block_addr(e.pblk, 0)?,
                e.cblks.saturating_mul(self.bs()),
            )
        };
        let bytes = match e.kind {
            Kind::Plain => {
                if z.advise & ADVISE_INTERLACED_PCLUSTER != 0 {
                    // The data is rotated inside its cluster: byte x of the
                    // extent sits at (clusterofs + x) mod the cluster size.
                    let lc = usize::try_from(z.lcluster_size()).unwrap_or(usize::MAX);
                    let k = usize::try_from(e.clusterofs).unwrap_or(usize::MAX);
                    if len > lc || k >= lc {
                        return Err(other(at, "interlaced plain cluster too long"));
                    }
                    let avail = self.inner.len.saturating_sub(at).min(lc as u64);
                    let mut stored = vec![0u8; usize::try_from(avail).unwrap_or(0)];
                    self.raw(at, &mut stored)?;
                    let mut buf = Vec::with_capacity(len);
                    for x in 0..len {
                        let i = k.saturating_add(x).checked_rem(lc).unwrap_or(0);
                        buf.push(
                            *stored
                                .get(i)
                                .ok_or_else(|| other(at, "interlaced cluster is short"))?,
                        );
                    }
                    buf
                } else {
                    let mut buf = vec![0u8; len];
                    self.raw(at, &mut buf)?;
                    buf
                }
            }
            Kind::Head1 | Kind::Head2 => {
                let alg = z
                    .algs
                    .get(usize::from(e.kind == Kind::Head2))
                    .copied()
                    .unwrap_or(0);
                let avail = self.inner.len.saturating_sub(at).min(stored);
                let mut input = vec![0u8; usize::try_from(avail).unwrap_or(0)];
                self.raw(at, &mut input)?;
                comp::decompress(
                    at,
                    alg,
                    &input,
                    len,
                    self.inner.sb.feature_incompat & INCOMPAT_ZERO_PADDING != 0,
                )?
            }
            Kind::NonHead => return Err(other(at, "extent head is a non-head")),
        };
        let c = Arc::new((e.start, bytes));
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some(Arc::clone(&c));
        }
        Ok(c)
    }

    fn packed_inode(&self) -> Result<Arc<FileData>> {
        if self.is_packed {
            return Err(other(self.inode.pos, "the packed inode points into itself"));
        }
        let mut slot = self
            .packed
            .lock()
            .map_err(|_| other(self.inode.pos, "packed inode lock poisoned"))?;
        if let Some(p) = slot.as_ref() {
            return Ok(Arc::clone(p));
        }
        let sb = &self.inner.sb;
        if sb.feature_incompat & INCOMPAT_FRAGMENTS == 0 || sb.packed_nid == 0 {
            return Err(other(self.inode.pos, "fragment without a packed inode"));
        }
        let inode = self.inner.inode(sb.packed_nid)?;
        let mut p = FileData::new(Arc::clone(&self.inner), inode)?;
        p.is_packed = true;
        let p = Arc::new(p);
        *slot = Some(Arc::clone(&p));
        Ok(p)
    }

    /// Reads from the packed inode, `base + at` bytes in.
    fn read_fragment(&self, base: u32, at: u64, buf: &mut [u8]) -> Result<()> {
        let packed = self.packed_inode()?;
        packed.read_at(u64::from(base).saturating_add(at), buf)
    }

    fn read_compressed(&self, z: &ZMap, offset: u64, buf: &mut [u8]) -> Result<()> {
        if z.frag_whole {
            return self.read_fragment(z.frag_off, offset, buf);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset.saturating_add(done as u64);
            let e = z.find(&self.inner, pos)?;
            if e.fragment {
                let within = pos.saturating_sub(e.start);
                let n = usize::try_from(e.end.saturating_sub(pos))
                    .unwrap_or(usize::MAX)
                    .min(buf.len().saturating_sub(done));
                let dst = buf
                    .get_mut(done..done.saturating_add(n))
                    .ok_or(Error::InvalidCursor)?;
                let from = u64::from(z.frag_off).saturating_add(within);
                self.read_fragment(0, from, dst)?;
                done = done.saturating_add(n);
                continue;
            }
            let data = self.extent_bytes(z, &e)?;
            let from = usize::try_from(pos.saturating_sub(data.0)).unwrap_or(usize::MAX);
            let src = data.1.get(from..).unwrap_or(&[]);
            let n = src.len().min(buf.len().saturating_sub(done));
            if n == 0 {
                return Err(other(self.inode.pos, "extent shorter than its range"));
            }
            buf.get_mut(done..done.saturating_add(n))
                .ok_or(Error::InvalidCursor)?
                .copy_from_slice(src.get(..n).unwrap_or(&[]));
            done = done.saturating_add(n);
        }
        Ok(())
    }
}

impl BlockSource for FileData {
    fn len(&self) -> u64 {
        self.inode.size
    }

    fn sector_size(&self) -> u32 {
        512
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_range(offset, buf.len(), self.inode.size)?;
        if buf.is_empty() {
            return Ok(());
        }
        match (&self.z, self.inode.layout) {
            (Some(z), _) => self.read_compressed(z, offset, buf),
            (None, Layout::FlatPlain | Layout::FlatInline) => self.read_flat(offset, buf),
            (None, Layout::ChunkBased) => self.read_chunked(offset, buf),
            (None, _) => Err(other(self.inode.pos, "compressed file without a map")),
        }
    }
}

fn kind_of(inode: &Inode) -> NodeKind {
    if inode.is_dir() {
        NodeKind::Directory
    } else if inode.is_file() {
        NodeKind::File
    } else if inode.is_link() {
        NodeKind::Symlink
    } else {
        NodeKind::Other
    }
}

fn mtime(inode: &Inode) -> Option<Timestamp> {
    inode.mtime.map(|(s, n)| {
        Timestamp::from_unix(i64::try_from(s).unwrap_or(i64::MAX), n.min(999_999_999))
    })
}

/// One name of a folder.
struct DirItem {
    nid: u64,
    name: Vec<u8>,
}

/// The names in the directory block `buf`.
fn parse_dir_block(at: u64, buf: &[u8], out: &mut Vec<DirItem>) -> Result<()> {
    let n = buf.len();
    if n < 12 {
        return Err(invalid(at, "directory block length", n as u64));
    }
    let first = usize::from(le16(buf, 8));
    if first < 12 || first % 12 != 0 || first > n {
        return Err(invalid(at, "first name offset", first as u64));
    }
    let count = first / 12;
    for i in 0..count {
        let d = i.saturating_mul(12);
        let nameoff = usize::from(le16(buf, d.saturating_add(8)));
        let next = if i.saturating_add(1) < count {
            usize::from(le16(buf, d.saturating_add(20)))
        } else {
            n
        };
        if nameoff < first || nameoff > next || next > n {
            return Err(invalid(at, "name offset", nameoff as u64));
        }
        let mut name = buf.get(nameoff..next).unwrap_or(&[]);
        if i.saturating_add(1) == count
            && let Some(z) = name.iter().position(|&b| b == 0)
        {
            name = name.get(..z).unwrap_or(&[]);
        }
        if name.is_empty() || name.len() > MAX_NAME {
            return Err(invalid(at, "name length", name.len() as u64));
        }
        out.push(DirItem {
            nid: le64(buf, d),
            name: name.to_vec(),
        });
    }
    Ok(())
}

struct ErofsDir {
    inner: Arc<Inner>,
    data: FileData,
    offset: u64,
    queue: std::collections::VecDeque<DirItem>,
    done: bool,
}

impl ErofsDir {
    fn fill(&mut self) -> Result<bool> {
        let size = self.data.inode.size;
        if self.offset >= size {
            return Ok(false);
        }
        let block = self.inner.sb.dir_block_size();
        let n = usize::try_from(size.saturating_sub(self.offset).min(block)).unwrap_or(0);
        let mut buf = vec![0u8; n];
        self.data.read_at(self.offset, &mut buf)?;
        let mut items = Vec::new();
        parse_dir_block(self.offset, &buf, &mut items)?;
        self.queue.extend(items);
        self.offset = self.offset.saturating_add(block);
        Ok(true)
    }
}

impl DirStream for ErofsDir {
    fn next_batch(&mut self, out: &mut DirBatch, max: usize) -> Result<DirProgress> {
        if self.done {
            return Ok(DirProgress::Done);
        }
        let mut added = 0usize;
        while added < max {
            let Some(item) = self.queue.pop_front() else {
                match self.fill() {
                    Ok(true) => continue,
                    Ok(false) => {
                        self.done = true;
                        return Ok(DirProgress::Done);
                    }
                    Err(e) => {
                        self.done = true;
                        return Err(e);
                    }
                }
            };
            if item.name == b"." || item.name == b".." {
                continue;
            }
            let name = String::from_utf8_lossy(&item.name).into_owned();
            let inode = self.inner.inode(item.nid);
            let (kind, size, modified) = match &inode {
                Ok(i) => (
                    kind_of(i),
                    matches!(kind_of(i), NodeKind::File | NodeKind::Symlink).then_some(i.size),
                    mtime(i),
                ),
                Err(_) => (NodeKind::Other, None, None),
            };
            out.push(DirEntry {
                node: NodeId(item.nid),
                name: &name,
                kind,
                size,
                resource_size: None,
                modified,
                flags: EntryFlags::EMPTY,
            });
            added = added.saturating_add(1);
        }
        Ok(DirProgress::More)
    }
}

impl Erofs {
    /// The block size of the image.
    pub fn block_size(&self) -> u32 {
        u32::try_from(self.inner.sb.block_size).unwrap_or(4096)
    }

    /// The volume label, empty when none is set.
    pub fn label(&self) -> &str {
        &self.inner.sb.name
    }

    /// The volume UUID.
    pub fn uuid(&self) -> [u8; 16] {
        self.inner.sb.uuid
    }

    fn link_target(&self, inode: &Inode) -> Result<String> {
        if inode.size > MAX_LINK {
            return Err(out_of_range(
                inode.pos,
                "link length",
                inode.size,
                "link limit",
                MAX_LINK,
            ));
        }
        let file = self.inner.file(inode)?;
        let mut buf = vec![0u8; usize::try_from(inode.size).unwrap_or(0)];
        file.read_at(0, &mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    fn dir_inode(&self, dir: NodeId) -> Result<Inode> {
        let inode = self.inner.inode(dir.0)?;
        if !inode.is_dir() {
            return Err(Error::NotADirectory { node: dir.0 });
        }
        Ok(inode)
    }

    /// Where the compressed or stored content of a file lives.
    fn runs(&self, inode: &Inode) -> Result<Vec<Extent>> {
        let file = self.inner.file(inode)?;
        let bs = self.inner.sb.block_size;
        let mut runs: Vec<Extent> = Vec::new();
        let mut push = |offset: u64, len: u64| {
            if len == 0 {
                return;
            }
            if let Some(last) = runs.last_mut()
                && last.offset.saturating_add(last.len) == offset
            {
                last.len = last.len.saturating_add(len);
                return;
            }
            runs.push(Extent { offset, len });
        };
        match (&file.z, inode.layout) {
            (Some(z), _) => {
                let mut pos = 0u64;
                let mut guard = 0u32;
                while pos < inode.size {
                    guard = guard.saturating_add(1);
                    if guard > MAX_EXTENT_RUNS {
                        return Err(out_of_range(
                            inode.pos,
                            "extents",
                            u64::from(guard),
                            "extent walk limit",
                            u64::from(MAX_EXTENT_RUNS),
                        ));
                    }
                    let e = z.find(&self.inner, pos)?;
                    let blocks = match e.kind {
                        Kind::Plain => e.end.saturating_sub(e.start).div_ceil(bs),
                        _ => e.cblks,
                    };
                    push(e.pblk.saturating_mul(bs), blocks.saturating_mul(bs));
                    pos = e.end;
                }
            }
            (None, Layout::FlatPlain) => push(u64::from(inode.iu).saturating_mul(bs), inode.size),
            (None, Layout::FlatInline) => {
                push(
                    u64::from(inode.iu).saturating_mul(bs),
                    round_down(inode.size, bs),
                );
            }
            (None, Layout::ChunkBased) => {
                let format = inode.iu & 0xFFFF;
                let chunk_bits = (format & 0x1F).saturating_add(self.inner.sb.block_bits);
                if chunk_bits > 40 {
                    return Err(invalid(inode.pos, "chunk bits", u64::from(chunk_bits)));
                }
                let indexes = format & 0x20 != 0;
                let entry = if indexes { 8u64 } else { 4 };
                let table = align_up(inode.body_pos(), entry);
                let chunk = pow2(chunk_bits);
                let count = inode.size.div_ceil(chunk);
                if count > u64::from(MAX_EXTENT_RUNS) {
                    return Err(out_of_range(
                        inode.pos,
                        "chunks",
                        count,
                        "extent walk limit",
                        u64::from(MAX_EXTENT_RUNS),
                    ));
                }
                for i in 0..count {
                    let e = self.inner.read(
                        table.saturating_add(i.saturating_mul(entry)),
                        usize::try_from(entry).unwrap_or(4),
                    )?;
                    let blk = if indexes { le32(&e, 4) } else { le32(&e, 0) };
                    if blk != NULL_ADDR {
                        let len = chunk.min(inode.size.saturating_sub(i.saturating_mul(chunk)));
                        push(u64::from(blk).saturating_mul(bs), len);
                    }
                }
            }
            (None, _) => {}
        }
        Ok(runs)
    }
}

impl FileSystem for Erofs {
    fn capabilities(&self) -> Option<&'static atlas_fs_core::capability::Capabilities> {
        crate::CAPABILITIES.first()
    }

    /// The superblock's UUID; `None` when it is all zero (the image was made without one).
    fn volume_uuid(&self) -> Option<atlas_fs_core::fs::VolumeUuid> {
        let uuid = self.inner.sb.uuid;
        uuid.iter()
            .any(|b| *b != 0)
            .then_some(atlas_fs_core::fs::VolumeUuid::Uuid(uuid))
    }

    fn info(&self) -> VolumeInfo {
        let sb = &self.inner.sb;
        let mut info = VolumeInfo::new(if sb.name.is_empty() {
            "EROFS"
        } else {
            sb.name.as_str()
        });
        info.format = Some("EROFS");
        info.total_bytes = Some(
            sb.blocks
                .saturating_mul(sb.block_size)
                .min(self.inner.len)
                .max(self.inner.len.min(sb.block_size)),
        );
        info
    }

    fn root(&self) -> NodeId {
        NodeId(self.inner.sb.root_nid)
    }

    fn metadata(&self, node: NodeId) -> Result<Metadata> {
        let inode = self.inner.inode(node.0)?;
        let kind = kind_of(&inode);
        let link_target = if kind == NodeKind::Symlink {
            Some(self.link_target(&inode)?)
        } else {
            None
        };
        let attributes = self
            .inner
            .xattr_entries(&inode)
            .ok()
            .map(|v| u32::try_from(v.len()).unwrap_or(u32::MAX));
        Ok(Metadata {
            node,
            kind,
            size: (kind != NodeKind::Directory).then_some(inode.size),
            resource_size: None,
            created: None,
            modified: mtime(&inode),
            accessed: None,
            flags: EntryFlags::EMPTY,
            link_target,
            finder_codes: None,
            owner: Some(Owner {
                user: inode.uid,
                group: inode.gid,
                mode: inode.mode,
            }),
            attributes,
            finder_info: None,
        })
    }

    fn lookup(&self, dir: NodeId, name: &str) -> Result<Option<NodeId>> {
        let inode = self.dir_inode(dir)?;
        let data = self.inner.file(&inode)?;
        let block = self.inner.sb.dir_block_size();
        let mut offset = 0u64;
        let mut items = Vec::new();
        while offset < inode.size {
            let n = usize::try_from(inode.size.saturating_sub(offset).min(block)).unwrap_or(0);
            let mut buf = vec![0u8; n];
            data.read_at(offset, &mut buf)?;
            items.clear();
            parse_dir_block(offset, &buf, &mut items)?;
            if let Some(hit) = items.iter().find(|i| i.name == name.as_bytes()) {
                return Ok(Some(NodeId(hit.nid)));
            }
            offset = offset.saturating_add(block);
        }
        Ok(None)
    }

    fn read_dir(&self, dir: NodeId) -> Result<Box<dyn DirStream>> {
        let inode = self.dir_inode(dir)?;
        Ok(Box::new(ErofsDir {
            inner: Arc::clone(&self.inner),
            data: self.inner.file(&inode)?,
            offset: 0,
            queue: std::collections::VecDeque::new(),
            done: false,
        }))
    }

    fn extents(&self, node: NodeId, stream: Stream) -> Result<Vec<Extent>> {
        let inode = self.inner.inode(node.0)?;
        if inode.is_dir() {
            return Err(Error::IsADirectory { node: node.0 });
        }
        if stream == Stream::Resource {
            return Err(Error::NoSuchStream { node: node.0 });
        }
        self.runs(&inode)
    }

    fn open(&self, node: NodeId, stream: Stream) -> Result<Arc<dyn BlockSource>> {
        let inode = self.inner.inode(node.0)?;
        if inode.is_dir() {
            return Err(Error::IsADirectory { node: node.0 });
        }
        if stream == Stream::Resource {
            return Err(Error::NoSuchStream { node: node.0 });
        }
        if !(inode.is_file() || inode.is_link()) {
            return Err(Error::NoSuchStream { node: node.0 });
        }
        Ok(Arc::new(self.inner.file(&inode)?))
    }

    fn xattrs(&self, node: NodeId) -> Result<Vec<XattrInfo>> {
        let inode = self.inner.inode(node.0)?;
        Ok(self
            .inner
            .xattr_entries(&inode)?
            .into_iter()
            .map(|e| XattrInfo {
                name: e.name,
                size: u64::from(e.value_len),
            })
            .collect())
    }

    fn read_xattr(&self, node: NodeId, name: &str, max: usize) -> Result<Option<Vec<u8>>> {
        let inode = self.inner.inode(node.0)?;
        let Some(e) = self
            .inner
            .xattr_entries(&inode)?
            .into_iter()
            .find(|e| e.name == name)
        else {
            return Ok(None);
        };
        let len = usize::from(e.value_len);
        if len > max {
            return Err(Error::Unsupported(
                "extended attribute value larger than the limit".into(),
            ));
        }
        Ok(Some(self.inner.read(e.value_at, len)?))
    }
}

impl std::fmt::Debug for Erofs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Erofs")
            .field("block_size", &self.inner.sb.block_size)
            .field("label", &self.inner.sb.name)
            .finish()
    }
}

#[allow(dead_code)]
fn _use(e: &XEntry) -> u8 {
    e.name_len
}

impl Erofs {
    /// The number of inodes the superblock records.
    pub fn inode_count(&self) -> u64 {
        self.inner.sb.inos
    }
}
