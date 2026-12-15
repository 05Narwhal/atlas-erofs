// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::unwrap_used,
    clippy::expect_used
)]
//! Prints one line per entry of an EROFS image, for comparing with the
//! source tree and with the kernel's mount: `path kind mode uid gid size
//! sha256-or-target xattrs`. Usage: `manifest image.erofs`.

use std::sync::Arc;

use atlas_fs_core::fs::{FileSystem, NodeId, NodeKind, Stream};
use atlas_fs_core::io::file::FileSource;
use sha2::{Digest, Sha256};

fn walk(fs: &dyn FileSystem, dir: NodeId, path: &str, out: &mut Vec<String>) {
    let mut stream = fs.read_dir(dir).unwrap();
    let mut batch = atlas_fs_core::fs::DirBatch::new();
    let mut items = Vec::new();
    loop {
        batch.clear();
        let progress = stream.next_batch(&mut batch, 64).unwrap();
        for e in batch.iter() {
            items.push((e.name.to_string(), e.node, e.kind));
        }
        if matches!(progress, atlas_fs_core::fs::DirProgress::Done) {
            break;
        }
    }
    for (name, node, kind) in items {
        let p = format!("{path}/{name}");
        let md = fs.metadata(node).unwrap();
        let owner = md.owner.unwrap();
        let (k, last) = match kind {
            NodeKind::Directory => ("d", "-".to_string()),
            NodeKind::File => {
                let src = fs.open(node, Stream::Data).unwrap();
                let mut data = vec![0u8; usize::try_from(src.len()).unwrap()];
                if let Err(e) = src.read_at(0, &mut data) {
                    ("f", format!("ERROR {e}"))
                } else {
                    let mut h = Sha256::new();
                    h.update(&data);
                    ("f", format!("{:x}", h.finalize()))
                }
            }
            NodeKind::Symlink => ("l", md.link_target.clone().unwrap()),
            NodeKind::Other => ("o", "-".to_string()),
        };
        let mut x = fs.xattrs(node).unwrap();
        x.sort_by(|a, b| a.name.cmp(&b.name));
        let xs: Vec<String> = x
            .iter()
            .map(|a| {
                let v = fs.read_xattr(node, &a.name, 1 << 20).unwrap().unwrap();
                format!(
                    "{}={}",
                    a.name,
                    v.iter().map(|b| format!("{b:02x}")).collect::<String>()
                )
            })
            .collect();
        let size = if kind == NodeKind::Directory {
            "-".into()
        } else {
            md.size.unwrap().to_string()
        };
        out.push(format!(
            "{p}\t{k}\t{:o}\t{}\t{}\t{size}\t{last}\t{}",
            owner.mode & 0o7777,
            owner.user,
            owner.group,
            xs.join(",")
        ));
        if kind == NodeKind::Directory {
            walk(fs, node, &p, out);
        }
    }
}

fn main() {
    let path = std::env::args().nth(1).expect("image path");
    let src = Arc::new(FileSource::open(path.as_ref()).unwrap());
    let fs = atlas_erofs::mount(src).unwrap();
    let mut out = Vec::new();
    walk(&fs, fs.root(), "", &mut out);
    out.sort();
    for l in out {
        println!("{l}");
    }
}
