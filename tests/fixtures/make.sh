#!/bin/bash
# Rebuilds the fixture images with mkfs.erofs (erofs-utils 1.9) from the
# source tree in this folder. Run in WSL or Linux with a filesystem that keeps
# extended attributes:  bash make.sh
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$(mktemp -d "$HOME/erofs-fixture.XXXXXX")
cp -a "$HERE/src/." "$WORK/"
cd "$WORK"
setfattr -n user.comment -v "a note" hello.txt
setfattr -n security.selinux -v "u:object_r:x:s0" hello.txt
setfattr -n user.one -v 1 dir
ln -sf hello.txt link
ln -f hello.txt hard.txt
find "$WORK" -type f -exec chmod 644 {} +; find "$WORK" -type d -exec chmod 755 {} +
T="-T 1700000000 --all-root"
WORK2=$(mktemp -d "$HOME/erofs-fixture.XXXXXX")
cp -a "$WORK/." "$WORK2/"
rm -rf "$WORK2/many"
OUT="$HERE/images"
mkdir -p "$OUT"
rm -f "$OUT"/*.erofs
mkfs.erofs $T "$OUT/plain.erofs" "$WORK" >/dev/null
mkfs.erofs $T -b1024 "$OUT/b1024.erofs" "$WORK2" >/dev/null
mkfs.erofs $T -E force-inode-compact "$OUT/compact.erofs" "$WORK2" >/dev/null
mkfs.erofs $T -E force-inode-extended "$OUT/extended.erofs" "$WORK2" >/dev/null
mkfs.erofs $T --chunksize=4096 "$OUT/chunk.erofs" "$WORK2" >/dev/null
mkfs.erofs $T -zlz4hc "$OUT/lz4.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zlz4hc -C65536 "$OUT/lz4big.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zlz4hc -E legacy-compress "$OUT/lz4legacy.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zlzma "$OUT/lzma.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zdeflate "$OUT/deflate.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zzstd "$OUT/zstd.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zlz4hc -E ztailpacking "$OUT/tail.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zlz4hc,level=1 -E fragments "$OUT/frag.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zlz4hc -E dedupe "$OUT/dedupe.erofs" "$WORK" >/dev/null
mkfs.erofs $T -zlz4hc --zD "$OUT/dirz.erofs" "$WORK" >/dev/null
rm -rf "$WORK" "$WORK2"
ls -l "$OUT"
