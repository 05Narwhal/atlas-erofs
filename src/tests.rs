// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The fixtures in `tests/fixtures/images` were made by `mkfs.erofs` (erofs-utils
//! 1.9) from `tests/fixtures/src`: every layout and compressor the reader
//! handles, read back and compared with the source files.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use atlas_fs_core::error::Error;
use atlas_fs_core::fs::{DirBatch, DirProgress, FileSystem, NodeId, NodeKind, Stream};
use atlas_fs_core::io::block::MemSource;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn image(name: &str) -> Vec<u8> {
    std::fs::read(fixtures().join("images").join(format!("{name}.erofs"))).unwrap()
}

fn mount(bytes: Vec<u8>) -> Result<crate::Erofs, Error> {
    crate::mount(Arc::new(MemSource::new(bytes)))
}

/// What a walk found at one path.
#[derive(Debug, PartialEq)]
enum Found {
    Dir,
    File(Vec<u8>),
    Link(String),
    Other,
}

/// Walks the tree, reading every file; stops quietly at the first error when
/// `lenient`, else panics with it.
fn walk(
    fs: &dyn FileSystem,
    dir: NodeId,
    path: &str,
    out: &mut BTreeMap<String, Found>,
    lenient: bool,
) {
    let Ok(mut stream) = fs.read_dir(dir) else {
        assert!(lenient, "read_dir {path}");
        return;
    };
    let mut items = Vec::new();
    let mut batch = DirBatch::new();
    loop {
        batch.clear();
        let progress = match stream.next_batch(&mut batch, 50) {
            Ok(p) => p,
            Err(e) => {
                assert!(lenient, "listing {path}: {e}");
                break;
            }
        };
        for e in batch.iter() {
            items.push((e.name.to_string(), e.node, e.kind));
        }
        if matches!(progress, DirProgress::Done) {
            break;
        }
    }
    for (name, node, kind) in items {
        let p = format!("{path}/{name}");
        let found = match kind {
            NodeKind::Directory => {
                walk(fs, node, &p, out, lenient);
                Found::Dir
            }
            NodeKind::File => {
                let Ok(src) = fs.open(node, Stream::Data) else {
                    assert!(lenient, "open {p}");
                    continue;
                };
                let mut data = vec![0u8; usize::try_from(src.len().min(1 << 22)).unwrap()];
                match src.read_at(0, &mut data) {
                    Ok(()) => Found::File(data),
                    Err(e) => {
                        assert!(lenient, "read {p}: {e}");
                        continue;
                    }
                }
            }
            NodeKind::Symlink => match fs.metadata(node) {
                Ok(m) => Found::Link(m.link_target.unwrap_or_default()),
                Err(e) => {
                    assert!(lenient, "metadata {p}: {e}");
                    continue;
                }
            },
            NodeKind::Other => Found::Other,
        };
        out.insert(p, found);
    }
}

fn source_files() -> BTreeMap<String, Vec<u8>> {
    fn rec(dir: &std::path::Path, rel: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = format!("{rel}/{}", e.file_name().to_string_lossy());
            if e.file_type().unwrap().is_dir() {
                rec(&e.path(), &p, out);
            } else {
                out.insert(p, std::fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    rec(&fixtures().join("src"), "", &mut out);
    out
}

/// Every fixture: the name, and whether it holds the `many` folder.
const IMAGES: [(&str, bool); 15] = [
    ("plain", true),
    ("b1024", false),
    ("compact", false),
    ("extended", false),
    ("chunk", false),
    ("lz4", true),
    ("lz4big", true),
    ("lz4legacy", true),
    ("lzma", true),
    ("deflate", true),
    ("zstd", true),
    ("tail", true),
    ("frag", true),
    ("dedupe", true),
    ("dirz", true),
];

#[test]
fn every_layout_and_compressor_reads_back_like_its_source() {
    let source = source_files();
    for (name, many) in IMAGES {
        let fs = mount(image(name)).unwrap();
        let mut found = BTreeMap::new();
        walk(&fs, fs.root(), "", &mut found, false);
        for (path, data) in &source {
            if !many && path.starts_with("/many/") {
                continue;
            }
            assert_eq!(
                found.get(path),
                Some(&Found::File(data.clone())),
                "{name}: {path}"
            );
        }
        assert_eq!(
            found.get("/link"),
            Some(&Found::Link("hello.txt".into())),
            "{name}"
        );
        assert_eq!(found.get("/dir"), Some(&Found::Dir), "{name}");
        let files = found.keys().filter(|k| k.starts_with("/many/")).count();
        assert_eq!(files, if many { 119 } else { 0 }, "{name}: many");
    }
}

#[test]
fn xattrs_modes_times_and_hard_links() {
    let fs = mount(image("plain")).unwrap();
    let hello = fs.lookup(fs.root(), "hello.txt").unwrap().unwrap();
    let hard = fs.lookup(fs.root(), "hard.txt").unwrap().unwrap();
    assert_eq!(hello, hard, "a hard link shares its inode");
    let mut names: Vec<_> = fs
        .xattrs(hello)
        .unwrap()
        .into_iter()
        .map(|x| x.name)
        .collect();
    names.sort();
    assert_eq!(names, ["security.selinux", "user.comment"]);
    assert_eq!(
        fs.read_xattr(hello, "user.comment", 100)
            .unwrap()
            .as_deref(),
        Some(&b"a note"[..])
    );
    assert!(fs.read_xattr(hello, "user.comment", 3).is_err());
    assert_eq!(fs.read_xattr(hello, "user.nothing", 100).unwrap(), None);
    let md = fs.metadata(hello).unwrap();
    let owner = md.owner.unwrap();
    assert_eq!(
        (owner.mode & 0o7777, owner.user, owner.group),
        (0o644, 0, 0)
    );
    assert_eq!(md.modified.unwrap().unix_seconds(), 1_700_000_000);
    assert_eq!(md.attributes, Some(2));
    assert_eq!(md.size, Some(6));
    // A directory is not a file.
    let dir = fs.lookup(fs.root(), "dir").unwrap().unwrap();
    assert!(matches!(
        fs.open(dir, Stream::Data),
        Err(Error::IsADirectory { .. })
    ));
    assert!(fs.lookup(fs.root(), "no such name").unwrap().is_none());
}

#[test]
fn compressed_files_report_where_their_clusters_are() {
    for name in ["lz4", "lzma", "plain", "chunk", "tail"] {
        let bytes = image(name);
        let len = bytes.len() as u64;
        let fs = mount(bytes).unwrap();
        let node = fs.lookup(fs.root(), "text.txt").unwrap().unwrap();
        let runs = fs.extents(node, Stream::Data).unwrap();
        assert!(!runs.is_empty(), "{name}");
        for r in &runs {
            assert!(r.len > 0 && r.offset + r.len <= len, "{name}: {r:?}");
        }
    }
}

#[test]
fn damaged_and_cut_images_return_errors_and_never_panic() {
    for name in [
        "plain",
        "chunk",
        "lz4",
        "lz4big",
        "lz4legacy",
        "lzma",
        "deflate",
        "zstd",
        "tail",
        "frag",
        "dedupe",
        "dirz",
    ] {
        let good = image(name);
        let mut places: Vec<usize> = (1024..1100).step_by(3).collect();
        places.extend((1100..good.len()).step_by(523));
        for p in places {
            for flip in [0xffu8, 0x04] {
                let mut bad = good.clone();
                bad[p] ^= flip;
                if let Ok(fs) = mount(bad) {
                    let mut found = BTreeMap::new();
                    walk(&fs, fs.root(), "", &mut found, true);
                }
            }
        }
        for cut in (1000..good.len()).step_by(1499) {
            if let Ok(fs) = mount(good[..cut].to_vec()) {
                let mut found = BTreeMap::new();
                walk(&fs, fs.root(), "", &mut found, true);
            }
        }
    }
}

#[test]
fn a_feature_it_cannot_read_is_refused_by_name() {
    let mut bytes = image("plain");
    // feature_incompat is at 80 of the superblock: set a bit this reader does not know.
    bytes[1024 + 80] |= 0x80;
    match mount(bytes) {
        Err(Error::Unsupported(what)) => assert!(what.contains("0x80"), "{what}"),
        other => panic!("{other:?}"),
    }
    let mut bytes = image("plain");
    bytes[1024] ^= 1;
    assert!(matches!(mount(bytes), Err(Error::Corrupt(_))));
    assert!(mount(vec![0u8; 100]).is_err());
}

#[test]
fn a_cluster_larger_than_the_limit_is_an_error_not_an_allocation() {
    // A file claiming 2^50 bytes in a compressed layout must fail before any big buffer.
    let mut bytes = image("lz4");
    let fs = mount(bytes.clone()).unwrap();
    let node = fs.lookup(fs.root(), "text.txt").unwrap().unwrap();
    // nid is the node id; the inode is at meta_blkaddr * 4096 + nid * 32 and its size at +8.
    let at = (node.0 * 32) as usize;
    bytes[at + 8..at + 12].copy_from_slice(&u32::MAX.to_le_bytes());
    let fs = mount(bytes).unwrap();
    // The index of a 4 GiB file does not fit in the image: refused when opened.
    assert!(fs.open(node, Stream::Data).is_err());
}

/// Found by fuzzing: a packed inode whose own fragments point at the packed inode recursed until
/// the stack ran out.
#[test]
fn a_packed_inode_that_points_into_itself_is_an_error() {
    let bytes = std::fs::read(fixtures().join("crash-packed-loop.erofs")).unwrap();
    if let Ok(fs) = mount(bytes) {
        let mut found = BTreeMap::new();
        walk(&fs, fs.root(), "", &mut found, true);
    }
}
