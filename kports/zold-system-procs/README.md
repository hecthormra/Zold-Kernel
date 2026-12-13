# zold-system-procs — process tools

Status: **implemented subset, natively in Rust**: `ps`
(`user/src/bin/ps.rs`) enumerates `/proc/<pid>/status`, which the compat
layer synthesizes from the cooperative process registry.  Suspended forked
parents report `S`; the running process reports `R`.  `ps -p PID` filters to
one process.

`top` and interactive refresh are not ported yet; they will join once the
scheduler and `/proc` expose per-process CPU accounting.
