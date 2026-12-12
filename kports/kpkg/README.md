# kpkg — shell-script package manager

Status: **implemented.**  `kpkg` in this directory is the whole package
manager: a single POSIX shell script, executed by `/bin/ksh` on ZoldOS and
by `sh` on a host.  There is no compiled `kpkg` binary anywhere.

* `kpkg list` enumerates `<repo>/*/recipe.sh`.
* `kpkg info <pkg>` sources a recipe and prints its metadata.
* `kpkg fetch <pkg>` materialises the recipe source into `$KPKG_WORK`.
* `kpkg build <pkg>` runs the recipe `build.sh` / `package.sh` with
  `$srcdir`, `$builddir`, `$pkgdir` and `$prefix` exported.
* `kpkg install <pkg>` builds, copies the staging tree into
  `$KPKG_PREFIX` and records a file manifest under
  `var/lib/kpkg/<pkg>.files`.
* `kpkg remove <pkg>` deletes exactly the manifest paths (with traversal
  checks); `kpkg query <pkg>` tests for the manifest.

The default build image ships this script at `/bin/kpkg` and the recipe
repository at `/kports`.  Host-side proof lives in
`scripts/kpkg-test.sh`.
