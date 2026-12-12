# rc-config — system configuration templates

Status: **templates.**  Ships `usr/share/rc-config/rc.conf.example`, the
canonical `KEY=value` configuration shape.  There is no rc.conf parser in
`kinit` yet — boot configuration today is the fixed script set in
`kinit-rc` (`/etc/kinit.d`) — so this package installs documentation-grade
templates like `kinit-scripts`, and fails no builds by pretending a
parser exists.
