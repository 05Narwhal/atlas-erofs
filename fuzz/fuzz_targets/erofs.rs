// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Fuzzes the EROFS reader: the superblock, inodes, directories, xattrs, the compression map and
//! the four decompressors, by mounting, walking the tree and reading the start of every file.

#![no_main]

use std::sync::Arc;

use atlas_fs_core::fs::{DirBatch, DirProgress, FileSystem, NodeId, NodeKind, Stream};
use atlas_fs_core::io::block::MemSource;
use libfuzzer_sys::fuzz_target;

fn walk(fs: &dyn FileSystem, dir: NodeId, depth: u32, budget: &mut u32) {
    if depth > 8 {
        return;
    }
    let Ok(mut stream) = fs.read_dir(dir) else {
        return;
    };
    let mut items = Vec::new();
    let mut batch = DirBatch::new();
    loop {
        batch.clear();
        let Ok(progress) = stream.next_batch(&mut batch, 50) else {
            break;
        };
        for e in batch.iter() {
            items.push((e.node, e.kind));
        }
        if matches!(progress, DirProgress::Done) || items.len() > 256 {
            break;
        }
    }
    for (node, kind) in items {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let _ = fs.metadata(node);
        match kind {
            NodeKind::Directory => walk(fs, node, depth + 1, budget),
            NodeKind::File => {
                if let Ok(src) = fs.open(node, Stream::Data) {
                    let n = src.len().min(1 << 16) as usize;
                    let mut data = vec![0u8; n];
                    let _ = src.read_at(0, &mut data);
                }
            }
            _ => {}
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(fs) = atlas_erofs::mount(Arc::new(MemSource::new(data.to_vec()))) else {
        return;
    };
    let mut budget = 2000;
    walk(&fs, fs.root(), 0, &mut budget);
});
