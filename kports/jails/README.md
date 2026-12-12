# jails — process isolation (minimal)

Status: **chroot-like confinement only.**  The kernel compat layer already
provides `chroot` semantics (a jail `root` prefix plus clamped `..` in
path resolution) and `ksh` exposes it as the `jail` builtin.  This package
is the tiny shell launcher `jail <root> <command>...`.  There are no
namespaces, uid separation or resource limits yet; those need new kernel
mechanisms first and must not be faked here.
