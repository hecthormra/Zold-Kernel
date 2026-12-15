# xz — native xz subset

Implemented natively in Rust (`user/src/bin/xz.rs`, built by the `xz`
kports recipe and by `scripts/user-build.sh` into the image).

The compressor emits a spec-valid `.xz` stream (header magic + CRC32
stream flags, one block, a backward-size index, stream footer) whose
LZMA2 filter uses *uncompressed* chunks (control `0x01`/`0x02`).  Any
standard `xz`/`unxz` reads the output back; the payload is simply not
compressed.  The decompressor accepts that same uncompressed-chunk form
(check `none`) and rejects compressed chunks and other checks with a
clear error instead of guessing.

Usage: `xz [-c] [-d|-x] [-k] [file...]`; no file means stdin/stdout.
