## Layouts and compressors

EROFS is a read-only file system. An image is made once, by `mkfs.erofs`, and never changed in place. This crate reads images and writes nothing.

A superblock at byte 1024 gives the block size, 512 bytes to 64 KiB, and where the metadata starts. Inodes are addressed by number. Each is *compact* (32 bytes) or *extended* (64 bytes). Each file's data is stored in one of these ways:

| Layout | Data |
|---|---|
| Plain | one run of blocks |
| Inline | whole blocks, with the tail right after the inode |
| Chunked | a table of chunks, which may have holes |
| Compressed | clusters, with a full or a compact index |

Compressed clusters use **LZ4** (legacy and current), **LZMA** (MicroLZMA), **DEFLATE** or **Zstandard**. Big clusters, inline tail clusters, fragments and deduplicated data are read too.

## Opening an image

[`mount`] takes any [`BlockSource`](atlas_fs_core::io::block::BlockSource).

```rust,no_run
use std::path::Path;
use std::sync::Arc;

use atlas_fs_core::io::file::FileSource;

# fn main() -> Result<(), atlas_fs_core::error::Error> {
let source = Arc::new(FileSource::open(Path::new("system.erofs"))?);
let image = atlas_erofs::mount(source)?;
println!("{:?}, {} inodes, {}-byte blocks", image.label(), image.inode_count(), image.block_size());
# Ok(())
# }
```

Mounting fails when the superblock is missing or its values are out of range, when the root is not a folder, and when the image uses an incompatible feature this crate does not know. That last error names the feature bits.

## Reading files and folders

[`Erofs`] implements [`FileSystem`](atlas_fs_core::fs::FileSystem).

```rust,no_run
use atlas_fs_core::error::Result;
use atlas_fs_core::fs::{FileSystem, Stream};
use atlas_fs_core::io::block::BlockSource;

fn read_build_properties(image: &atlas_erofs::Erofs) -> Result<Option<Vec<u8>>> {
    let Some(node) = image.lookup(image.root(), "build.prop")? else {
        return Ok(None);
    };
    for attribute in image.xattrs(node)? {
        println!("{} = {:?}", attribute.name, image.read_xattr(node, &attribute.name, 4096)?);
    }
    let content = image.open(node, Stream::Data)?;
    let mut bytes = vec![0; content.len() as usize];
    content.read_at(0, &mut bytes)?;
    Ok(Some(bytes))
}
```

- **Names** are case-sensitive. Bytes that are not UTF-8 are replaced.
- **Node ids** are inode numbers. Hard links are two names with one id.
- **Metadata** holds the modification time, owner, group and mode. A compact inode has no time of its own and takes the image's build time, if the image says so.
- **Symbolic links** report their target, up to 65,535 bytes.
- **Devices, sockets and FIFOs** are listed as other. Device numbers are not reported.
- **Extended attributes** include shared ones. The built-in name prefixes, such as `user.` and `security.`, are resolved.
- **[`extents`](atlas_fs_core::fs::FileSystem::extents)** gives where a file's data is stored in the image. For a compressed file these are its compressed clusters.

A read decompresses only the clusters it touches. Each open file keeps the last cluster it decoded.

## Safety and limits

- No `unsafe` in this crate. It forbids it.
- Every length, offset and count from the image is checked before use. A decoded cluster is limited to 64 MiB.
- A fuzz target in `fuzz/` runs the reader on arbitrary bytes.
- Checksums are not verified.

Not supported:

- Writing, or building images.
- Data on a second device.
- Compressed metadata, and other newer incompatible features. The image is refused.
- Long name prefixes that an image defines for its own extended attributes. Such a name shows as `(prefix N).` followed by the rest of it.

The images used in tests were made by `mkfs.erofs`, and every file is compared with its source. The crate has not been tested on images from shipping devices.

[`CAPABILITIES`] is the same information as data: each feature, read and write, and how it is known.
