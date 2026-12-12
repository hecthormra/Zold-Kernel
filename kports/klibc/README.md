# klibc — Musl port (scaffold)

Status: **not built by default.**  This is the former `musl/` placeholder
under its package name.  The plan is unchanged: build musl statically for
`x86_64-linux-musl` (`ET_EXEC`, no interpreter), verify the ELF, and prove
binaries in ring 3 before anything ships.  The syscall surface musl needs
most (`read`, `write`, `openat`, `fstat`, `brk`, `mmap`, `arch_prctl`,
`clock_gettime`, `getdents64`, `poll`, `pipe2`, `dup2`, `fork`, `execve`,
`wait4`) already exists in `src/compat/linux/`; gaps are added there first,
in original Rust.  Zold-Kernel never vendors or links musl.

Note on naming: a build-time Linux UAPI header shim ("linux-kpi" in older
notes) belongs here, out of tree — it is not a Linux kernel and is never
linked into Zold-Kernel.
