# klibc — minimal freestanding C library (native subset)

Status: **implemented subset (v0.2.0).**  This is *not* musl: it is an
original, minimal C runtime for ZoldOS in `src/`:

- `src/klibc.h` — inline syscall wrappers (read/write/openat/close/
  exit/fork/execve/wait4/mmap/brk numbers), string/memory helpers,
  `kputs`.
- `src/start.S` — `_start` shim forwarding `argc/argv/envp` to
  `main()` (Linux stack-entry ABI), exiting with its status.
- `src/hello.c` — proof program printing `klibc: hello from C`.

Built by the recipe with the host C compiler in freestanding mode
(`-nostdlib -static -no-pie -ffreestanding`, load base `0x400000`,
`ET_EXEC`, no `PT_INTERP`) — the same contract as the Rust `zoldrt`
binaries.  The full musl port remains future work; this subset exists
so C programs can be developed and proven in ring 3 today.
