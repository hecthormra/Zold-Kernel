# kinit-rc — init run-command scripts

Status: **implemented.**  These `*.sh` scripts are installed to
`/etc/kinit.d/` (the default initramfs already ships them) and executed in
name order by the native `/bin/kinit`, which runs each script with
`/bin/ksh` and continues even if one fails.

* `01-motd.sh` — startup banner plus `/etc/motd`.
* `02-packages.sh` — `kpkg list`, proving the package repository at
  `/kports` and the shell-script `/bin/kpkg` are usable during boot.
