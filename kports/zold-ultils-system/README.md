# zold-ultils-system — system utilities

Status: **implemented subset, natively in Rust**:

- `uname` (`user/src/bin/uname.rs`, `SYS_UNAME`)
- `df` (`user/src/bin/df.rs`, `statfs`; UFS2 stats when mounted, initramfs
  fallback otherwise)
- `uptime` (`user/src/bin/uptime.rs`, `/proc/uptime`)

Not ported yet: `mount`/`umount` (single in-RAM UFS2 root, no mount table),
`top`/service control beyond `kinit` scripts.  They join the package as the
kernel gains the mechanisms — they are not faked here.
