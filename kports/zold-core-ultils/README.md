# zold-core-ultils — native core utilities

Status: **implemented subset, natively in Rust** (`user/src/bin/`):
`echo`, `cat`, `ls`, `pwd`, `true`, `false`, `mkdir`, `rm`, `touch`.
GNU coreutils binaries are *not* used; each applet is replaced by a
native implementation as it is ported.  This is the package name as
requested; `zoldos-coreutils` is the earlier recipe for the same crate.
This recipe rebuilds the same crate on a host for `kpkg` completeness.
