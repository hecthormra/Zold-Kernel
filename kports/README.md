# kports/ — out-of-tree ZoldOS packages

This directory is the **source package repository** consumed by `kpkg`
(`kports/kpkg/kpkg`, a pure shell script).  Nothing here is compiled by
`scripts/build.sh` or linked into `build/zold-kernel`; the Zold kernel
remains a self-contained, freestanding Rust binary with no external
dependencies.  The repository tree is copied into the initramfs at
`/kports` so `kpkg list` / `kpkg info` also work in ring 3.

## Package layout

Every package is a directory with a shell `recipe.sh`:

```
<repo>/<pkg>/recipe.sh     pkgname, pkgver, pkgdesc, arch, source, depends
<repo>/<pkg>/build.sh      optional build script (run by kpkg with $srcdir,
                           $builddir, $pkgdir, $prefix exported)
<repo>/<pkg>/package.sh    optional packaging script (payload into $pkgdir)
<repo>/<pkg>/src/          optional local source tree when source= is empty
```

`source` may be empty (use `src/`), a path relative to the recipe
directory, an absolute path, a `.tar` / `.tar.gz` / `.tgz` / `.tar.bz2` /
`.tar.xz` / `.zip` archive, or an `http://` / `https://` / `ftp://` URL
(downloaded with `wget` or `curl` when available).

## Packages

The requested package set (verbatim names) is recorded in `PACKAGES.md`;
every name there exists below as a recipe.  Real builds are proven by
`scripts/kpkg-test.sh` (repo completeness + `kpkg-deps`) and by staging
`kinit`, `zold-core-ultils`, `zold-system-lib` and `zold-kernel` with
`kpkg build`.  Scaffolds fail loudly in `build.sh`.

| Package | Status |
| --- | --- |
| `kpkg` | Implemented: entire package manager is the shell script `kpkg/kpkg`. |
| `kpkg-deps` | Implemented: prints recipes' dependency closure in install order. |
| `kinit` | Implemented natively in Rust (`user/src/bin/kinit.rs`); recipe rebuilds it on a host. |
| `kinit-rc` | Implemented: boot scripts installed to `/etc/kinit.d`. |
| `kinit-scripts` | Templates/examples, not installed by default. |
| `rc-config` | Templates: ships `rc.conf.example`; no parser in `kinit` yet. |
| `ksh` | Implemented natively in Rust (`user/src/bin/ksh.rs`); recipe builds the same crate on a host. |
| `kash` | Later bash-like variant scaffold (minimal `ksh` ships first). |
| `kzsh` | Later zsh-like variant scaffold. |
| `zold-core-ultils` | Implemented subset natively in Rust (`echo cat ls pwd true false mkdir rm touch`); requested spelling of the coreutils slot. |
| `zoldos-coreutils` | Earlier recipe for the same native crate (subset `echo cat ls pwd true false`). |
| `zold-system-lib` | Implemented: packages the `zoldrt` library (`usr/lib/libzoldrt.rlib`). |
| `zold-ultils-system` | Implemented subset natively in Rust (`uname df uptime`). |
| `zold-ultils-unix` | Implemented subset natively in Rust (`test basename dirname head wc`). |
| `zold-runtime-dir` | Runtime directory layout package (`bin`, `etc/kinit.d`, `var/lib/kpkg`, ...). |
| `jails` | Minimal `jail` launcher script on top of the kernel `chroot`-like confinement; no namespaces/uid isolation yet. |
| `zold-shadow` | Implemented authentication subset: `login` verifies `$6$` SHA-512-crypt hashes against `/etc/shadow` and drops to the account's uid/gid from `/etc/passwd`; user/group administration helpers live in `zold-user-permision`. |
| `zold-user-permision` | Implemented natively in Rust (`id`, `chmod`, `chown`) on the kernel credential model. |
| `zold-system-procs` | Implemented natively in Rust (`ps`) over the synthesized `/proc`. |
| `zold-system-tty` | Implemented natively in Rust (`stty`) over the termios ioctls. |
| `zold-kernel` | Implemented: builds the kernel from the surrounding tree, installs `boot/zold-kernel`. |
| `zold-kernel-modules` | Scaffold: no module loader exists; all drivers are built in. |
| `zold-loader-legacy` | Implemented: independent BIOS loader (`loader/`), installs `boot/zold-loader.img`. |
| `zold-loader-efi` | Implemented: freestanding Rust UEFI loader (`loader-efi/`), installs `boot/zold-loader-efi.efi` + ESP image. |
| `klibc` | Musl port scaffold (was `musl/`).  Needs a musl build against the compat ABI; not built by default. |
| `klibc-extensions` | GCC-extension scaffold for `klibc`. |
| `zold-headers` | Implemented: generates `usr/include/zold/abi.h` from `src/compat/linux/abi.rs`. |
| `kcc` | GCC-based compiler scaffold; the host GNU toolchain is used for now and is not shipped in the image. |
| `kcc++` | GCC C++ scaffold; depends on `kcc`, no C++ runtime exists yet. |
| `rust-minimal` | Scaffold based on the existing `rustc_codegen_gcc` project (no LLVM).  Sources are not vendored; see its README. |
| `rust-runtime` | Scaffold; depends on `rust-minimal`. |
| `zold-rust-kcc` | Scaffold: built rustc via GCC backend; bootstrap not wired yet. |
| `zold-rust-lib-kcc` | Scaffold: Rust std via `zold-rust-kcc`; blocked on that bootstrap. |
| `zold-binultils` | Scaffold (requested spelling); current builds use the host `ld.bfd`, which is not a Zold package. |
| `zoldos-binutils` | Earlier scaffold reserving the same binutils slot. |
| `grep` | Implemented subset natively in Rust (fixed-string, `-i -v -n -c`). |
| `tar` | Implemented subset natively in Rust (USTAR create/list/extract). |
| `sed` | Implemented subset natively in Rust (literal `s///`, `d`, `p`). |
| `xz` | Scaffold: not ported yet. |
| `vim` | Scaffold: not ported yet. |

## Rules

- Native Rust programs in `user/` and the kernel's own
  `src/compat/linux/` implementation come first.
- A recipe may only claim *built/installed* once it actually produces the
  payload and `scripts/kpkg-test.sh` (or a ring-3 smoke test) proves it.
  Scaffolds fail loudly in `build.sh` instead of pretending to succeed.
- The former `musl/` and `coreutils/` placeholders map to `klibc/` and
  `zoldos-coreutils/`; the former `linux-kpi/` placeholder is folded into
  the rule above: build-time UAPI headers only, never a Linux kernel and
  never linked into Zold-Kernel (the supported surface is the
  reimplemented syscall ABI in `src/compat/linux/`).
