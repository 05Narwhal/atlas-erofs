// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Read EROFS images.
//!
//! EROFS is the read-only filesystem of Android system partitions, container
//! images and Linux distribution images: a 128-byte superblock at byte 1024,
//! inodes of 32 or 64 bytes addressed by number, directories of sorted name
//! blocks, and file data stored plain, inline after the inode, in chunks, or
//! compressed in clusters (LZ4, LZMA, DEFLATE or Zstandard). This crate reads
//! all of those, with extended attributes, through `atlas-fs-core`'s
//! [`FileSystem`](atlas_fs_core::fs::FileSystem). The guide below covers each topic.
//!
//! Every length, offset and count read from the image is validated before use;
//! the readers return errors and never panic.
#![doc = include_str!("../docs/guide.md")]
#![forbid(unsafe_code)]
#![warn(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used
)]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::unimplemented,
        clippy::unwrap_used
    )
)]

mod comp;
mod format;
mod read;
#[cfg(test)]
mod tests;
mod zmap;

pub use read::{Erofs, mount};

mod capabilities;
pub use capabilities::CAPABILITIES;
