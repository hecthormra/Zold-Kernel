# zold-headers — generated ABI headers

Status: **implemented.**  `build.sh` runs `gen_headers.py`, which parses
`src/compat/linux/abi.rs` (the single source of truth for the implemented
public x86_64 syscall ABI) and generates `usr/include/zold/abi.h`:
syscall numbers, errno values (positive, as in C) and open/poll flags,
all prefixed `ZOLD_` so they coexist with host headers.  The header is
generated at build time — never hand-edited or copied from Linux — and
is for out-of-tree consumers such as the future `klibc` port; nothing
here is linked into Zold-Kernel.
