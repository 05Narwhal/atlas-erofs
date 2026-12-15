// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! What this crate can do, as data (Y5 A1). The README table is generated from it;
//! `tests/capabilities.rs` fails when the two drift apart.

use atlas_fs_core::capability::{Capabilities, Cell, Feature as F, Kind, Level as L};

const T: &str = "test:every_layout_and_compressor_reads_back_like_its_source";

const EROFS_READ: &[Cell] = &[
    Cell::new(F::Browse, L::GeneratedImages)
        .note("compact and extended inodes, block sizes 1 KiB and 4 KiB, compressed directories; made by mkfs.erofs; the mount of the Linux kernel lists the same tree")
        .proof(T),
    Cell::new(F::ReadData, L::GeneratedImages)
        .note("plain, inline, chunked, fragment and deduplicated data; every file equals its source")
        .proof(T),
    Cell::new(F::Compression, L::GeneratedImages)
        .note("LZ4 (legacy and current), LZMA, DEFLATE and Zstandard clusters; metadata compression is refused by name")
        .proof(T),
    Cell::new(F::SymLinks, L::GeneratedImages).proof(T),
    Cell::new(F::Metadata, L::GeneratedImages)
        .proof("test:xattrs_modes_times_and_hard_links"),
    Cell::new(F::Journal, L::NotApplicable),
    Cell::new(F::Xattrs, L::GeneratedImages)
        .proof("test:xattrs_modes_times_and_hard_links"),
    Cell::new(F::HardLinks, L::GeneratedImages)
        .proof("test:xattrs_modes_times_and_hard_links"),
];

const EROFS_WRITE: &[Cell] = &[
    Cell::new(F::Create, L::NotSupported),
    Cell::new(F::Rename, L::NotSupported),
    Cell::new(F::Remove, L::NotSupported),
    Cell::new(F::Overwrite, L::NotSupported),
    Cell::new(F::CrashSafety, L::NotSupported),
    Cell::new(F::VerifyAfterWrite, L::NotSupported),
];

/// What this crate reads and writes, per feature, and how each is known.
pub const CAPABILITIES: &[Capabilities] =
    &[
        Capabilities::new("erofs", "EROFS", Kind::Filesystem, EROFS_READ, EROFS_WRITE)
            .crate_name("atlas-erofs")
            .limits(&[
                "Read only: the format is built once by mkfs.erofs and never changed in place.",
            ]),
    ];
