# kpkg-deps — dependency order helper

Status: **implemented.**  A small POSIX shell script that reads the
`depends=` lines of recipes in `$KPKG_REPO` and prints the install
order (dependencies first, package last), deduplicated, failing on
unknown packages and cycles.  `kpkg install` itself only *validates*
that dependencies are already present; `kpkg-deps` answers in which
order to install them.
