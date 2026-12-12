# rust-minimal — Rust without LLVM (scaffold)

Status: **scaffold, based on `rustc_codegen_gcc`.**  The goal is a minimal
Rust compiler for ZoldOS that uses the GCC code-generation backend instead
of LLVM in the system.  Concretely:

1. Fetch/build the existing `rustc_codegen_gcc` project (sources are not
   vendored here; set `RUSTC_CODEGEN_GCC_SRC`).
2. Build a freestanding `rustc` (no LLVM) able to compile `user/` programs
   for `x86_64-unknown-linux-gnu`-style static ELFs.
3. Prove it by rebuilding `/bin/hello` in ring 3 before shipping anything.

Until that bootstrap is automated, the host `rustc` used by
`scripts/build.sh` still code-generates through its LLVM backend; the
*linker* step already uses GNU `ld.bfd`, not LLD.  `build.sh` therefore
fails loudly rather than pretending a compiler exists.
