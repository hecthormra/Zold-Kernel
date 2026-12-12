# zold-rust-lib-kcc — Rust std via GCC backend (scaffold)

Status: **scaffold.**  Reserved for the Rust standard library compiled
by `zold-rust-kcc`.  Today `user/` programs use the host toolchain's
`core`/`compiler-builtins` with `#![no_std]`; there is no separate shipped
std.  This recipe depends on `zold-rust-kcc` and fails loudly until that
bootstrap exists.
