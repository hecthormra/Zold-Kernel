# zold-ultils-system — system utilities

Status: **implemented subset, natively in Rust**: `uname`
(`user/src/bin/uname.rs`, via the compat layer's `SYS_UNAME`).

Not ported yet, because the kernel support does not exist: `df` (no
`statfs` syscall), `ps`/`top` (no process enumeration or `/proc`),
`mount`/`umount` (single in-RAM UFS2 root, no mount table), service
control beyond `kinit` scripts.  These join the package as the kernel
gains the mechanisms — they are not faked here.
