# zold-rust-kcc — Rust via GCC backend (scaffold)

Status: **scaffold, based on `rustc_codegen_gcc`.**  The `rust-minimal`
package reserves the compiler slot; this package is the requested name for
the built `zold-rust-kcc` compiler binary.  Until the bootstrap from the
existing `rustc_codegen_gcc` project is automated, the host `rustc` still
code-generates through its LLVM backend (the link step already uses GNU
`ld.bfd`).  `build.sh` fails loudly rather than pretending a compiler
exists.
