# atlas-erofs

**Read EROFS images (Android system partitions, container and distribution images) as a filesystem, in safe Rust.**

`atlas-erofs` opens an EROFS image from any `atlas-fs-core` `BlockSource` and exposes it as a read-only `FileSystem`: folders, files, symbolic links, devices, hard links, modes, owners, times and extended attributes. Part of the [Disk Atlas](https://disk-atlas.julianloy.com/docs) family.

## Features

- Inodes in the compact (32-byte) and extended (64-byte) forms; block sizes from 512 bytes to 64 KiB.
- File data stored plain, inline after the inode (tail packing), in chunks (chunk-based files, holes included), or compressed in clusters: **LZ4** (legacy and current), **LZMA** (MicroLZMA), **DEFLATE** and **Zstandard**; the compressed-index forms (compact and legacy), big pclusters, deduplicated and fragment data.
- Extended attributes, including the shared ones and the built-in name prefixes. The long prefixes an image can define itself are not resolved.
- Streaming: a file reads from the image on demand; nothing is staged.
- A feature this crate cannot read is refused by name, never decoded wrongly.

## Quick start

```rust,no_run
use std::sync::Arc;
use atlas_fs_core::fs::FileSystem;
use atlas_fs_core::io::file::FileSource;

let source = Arc::new(FileSource::open("system.erofs".as_ref())?);
let fs = atlas_erofs::mount(source)?;
let node = fs.lookup(fs.root(), "etc")?.expect("a folder called etc");
println!("{:?}", fs.metadata(node)?.owner);
# Ok::<(), atlas_fs_core::error::Error>(())
```

## Sources

Written from the public EROFS on-disk format documentation and the format of the LZ4, LZMA, DEFLATE and Zstandard streams; never from the kernel's or `erofs-utils`' source. Checked against images made by `mkfs.erofs` (every layout and compressor above, with every file compared byte for byte with its source tree) and against `dump.erofs` and the kernel's own mount in WSL.

## Safety and robustness

- **No `unsafe`.** The crate is `#![forbid(unsafe_code)]`.
- **On-disk bytes are hostile.** Every length, offset and count read from an image is validated before use. Damage is returned as an error, never a panic, an unchecked index or an unbounded loop; decoded cluster sizes are capped.
- **Lints enforce it.** Clippy's `indexing_slicing`, `arithmetic_side_effects`, `unwrap_used`, `expect_used` and `panic` lints are on for the library code.
- **Read-only.** Nothing in this crate writes to a disk or image.
- **Fuzzed.** A `cargo-fuzz` target in `fuzz/` runs the reader on arbitrary bytes.

## Install

```toml
[dependencies]
atlas-erofs = "26.2.0-a"
atlas-fs-core = "26.2.0-a"
```

Versions follow `26.MAJOR.MINOR-STAGE`: the year, the major and minor version, and a stage letter (`a` alpha, `b` beta, `s` stable). Cargo treats a stage suffix as a pre-release, so name the version exactly as above.

Minimum supported Rust version: 1.88 (edition 2024).

## Licence

Licensed under either of Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE)) or MIT license
([LICENSE-MIT](LICENSE-MIT)) at your option.

<!-- capabilities:erofs -->
**EROFS** (filesystem)

| Feature | Read | Write |
|---|---|---|
| Browse | generated images (`test:every_layout_and_compressor_reads_back_like_its_source`): compact and extended inodes, block sizes 1 KiB and 4 KiB, compressed directories; made by mkfs.erofs; the mount of the Linux kernel lists the same tree | - |
| Read data | generated images (`test:every_layout_and_compressor_reads_back_like_its_source`): plain, inline, chunked, fragment and deduplicated data; every file equals its source | - |
| Compression | generated images (`test:every_layout_and_compressor_reads_back_like_its_source`): LZ4 (legacy and current), LZMA, DEFLATE and Zstandard clusters; metadata compression is refused by name | - |
| Symbolic links | generated images (`test:every_layout_and_compressor_reads_back_like_its_source`) | - |
| Times, mode, owner | generated images (`test:xattrs_modes_times_and_hard_links`) | - |
| Journal | n/a | n/a |
| Extended attributes | generated images (`test:xattrs_modes_times_and_hard_links`) | - |
| Hard links | generated images (`test:xattrs_modes_times_and_hard_links`) | - |
| Create | - | not supported |
| Rename and move | - | not supported |
| Remove | - | not supported |
| Overwrite | - | not supported |
| Crash safety | - | not supported |
| Verify after write | - | not supported |

Limits and unsupported features:

- Read only: the format is built once by mkfs.erofs and never changed in place.
<!-- /capabilities:erofs -->
