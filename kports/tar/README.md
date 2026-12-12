# tar — native USTAR archive subset

Status: **implemented subset, natively in Rust** (`user/src/bin/tar.rs`):
create (`-cf`), list (`-tf`) and extract (`-xf`) for plain USTAR archives
of regular files (plus directory entries on extract).  No compression,
no sparse files, and creation rejects names over 100 bytes and directory
operands.  The kernel's read-only initramfs parser (`src/fs/tar.rs`) is a
separate implementation of the same format for boot.
