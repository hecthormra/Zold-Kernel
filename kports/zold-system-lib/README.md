# zold-system-lib — zoldrt runtime library

Status: **implemented.**  This packages the `zoldrt` library target of
the native userland crate (`user/src/lib.rs`): the freestanding syscall
wrappers (`open/read/write/fork/execve/wait4`, pipes, `poll`, directory
reading, string helpers) that every native program links against.
It is built with the same static, no-Libc flags as the programs and
installed as `usr/lib/libzoldrt.rlib`.
