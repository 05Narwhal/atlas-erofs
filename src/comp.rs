// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The four compressors of a compressed cluster. Each takes the stored bytes
//! of one physical cluster and the exact size they decompress to.

use std::io::{Cursor, Read};

use atlas_fs_core::error::Result;

use crate::format::other;

/// The compression algorithm numbers of the format.
pub(crate) const ALG_LZ4: u8 = 0;
pub(crate) const ALG_LZMA: u8 = 1;
pub(crate) const ALG_DEFLATE: u8 = 2;
pub(crate) const ALG_ZSTD: u8 = 3;

/// The smallest dictionary handed to LZMA.
const MIN_DICT: u32 = 4096;
/// The most bytes one cluster is decoded to.
const MAX_OUT: usize = 64 << 20;

/// Decompresses `input` with algorithm `alg` into exactly `size` bytes.
/// `zero_padded`: the data follows zero bytes that fill the front of the cluster.
pub(crate) fn decompress(
    at: u64,
    alg: u8,
    input: &[u8],
    size: usize,
    zero_padded: bool,
) -> Result<Vec<u8>> {
    let input = if zero_padded {
        let skip = input.iter().position(|&b| b != 0).unwrap_or(input.len());
        input.get(skip..).unwrap_or(&[])
    } else {
        input
    };
    let out = match alg {
        ALG_LZ4 => lz4(at, input, size)?,
        ALG_LZMA => lzma(at, input, size)?,
        ALG_DEFLATE => deflate(at, input, size)?,
        ALG_ZSTD => zstd(at, input, size)?,
        _ => return Err(other(at, "unknown compression algorithm")),
    };
    if out.len() != size {
        return Err(other(
            at,
            "compressed cluster decompresses to the wrong size",
        ));
    }
    Ok(out)
}

fn lz4(at: u64, input: &[u8], size: usize) -> Result<Vec<u8>> {
    if let Ok(v) = lz4_flex::block::decompress(input, size) {
        return Ok(v);
    }
    // A shared (deduplicated) cluster holds more than this extent uses: decode
    // the whole cluster, at most 255 bytes out per byte in, and keep the front.
    let cap = input.len().saturating_mul(255).min(MAX_OUT).max(size);
    let mut v = lz4_flex::block::decompress(input, cap)
        .map_err(|_| other(at, "LZ4 cluster does not decompress"))?;
    v.truncate(size);
    Ok(v)
}

/// MicroLZMA: a raw LZMA stream whose first byte is the inverted properties
/// byte where the range coder's leading zero byte would be.
fn lzma(at: u64, input: &[u8], size: usize) -> Result<Vec<u8>> {
    let (&first, rest) = input
        .split_first()
        .ok_or_else(|| other(at, "empty LZMA cluster"))?;
    let props = !first;
    let mut stream = Vec::with_capacity(rest.len().saturating_add(1));
    stream.push(0);
    stream.extend_from_slice(rest);
    let dict = u32::try_from(size).unwrap_or(u32::MAX).max(MIN_DICT);
    let mut reader = lzma_rust2::LzmaReader::new_with_props(
        Cursor::new(stream),
        u64::try_from(size).unwrap_or(0),
        props,
        dict,
        None,
    )
    .map_err(|_| other(at, "LZMA cluster has bad properties"))?;
    let mut out = vec![0u8; size];
    reader
        .read_exact(&mut out)
        .map_err(|_| other(at, "LZMA cluster does not decompress"))?;
    Ok(out)
}

fn deflate(at: u64, input: &[u8], size: usize) -> Result<Vec<u8>> {
    match miniz_oxide::inflate::decompress_to_vec_with_limit(input, size) {
        Ok(v) => Ok(v),
        // A shared cluster holds more than this extent uses: keep the front.
        Err(e) if e.status == miniz_oxide::inflate::TINFLStatus::HasMoreOutput => {
            let mut v = e.output;
            v.truncate(size);
            Ok(v)
        }
        Err(_) => Err(other(at, "DEFLATE cluster does not decompress")),
    }
}

fn zstd(at: u64, input: &[u8], size: usize) -> Result<Vec<u8>> {
    let mut decoder = zstd::stream::read::Decoder::new(input)
        .map_err(|_| other(at, "Zstandard cluster does not start a frame"))?;
    let mut out = vec![0u8; size];
    decoder
        .read_exact(&mut out)
        .map_err(|_| other(at, "Zstandard cluster does not decompress"))?;
    Ok(out)
}
