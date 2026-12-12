# zoldos-coreutils — native core utilities

Status: **implemented subset, natively in Rust** (`user/src/bin/`):
`echo`, `cat`, `ls`, `pwd`, `true`, `false` (plus `hello`, `ksh`, `kinit`
as separate programs).  GNU coreutils binaries are *not* used; each applet
is replaced by a native implementation as it is ported.  This recipe
rebuilds the same crate on a host for `kpkg` completeness.
