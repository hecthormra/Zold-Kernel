# zold-runtime-dir — runtime directory layout

Status: **implemented as a layout package.**  Its `package.sh` creates the
standard skeleton (`bin`, `etc/kinit.d`, `kports`, `var/lib/kpkg`,
`var/cache/kpkg`, `var/tmp/kpkg`, `tmp`, `usr/bin`,
`usr/share/kinit-scripts`).  The default initramfs currently materialises
the subset it needs (`/bin`, `/etc/kinit.d`, `/kports`) directly; this
package is the canonical layout target for `kpkg install` on a writable
root filesystem.
