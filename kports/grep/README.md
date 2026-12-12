# grep — native fixed-string search

Status: **implemented subset, natively in Rust** (`user/src/bin/grep.rs`).
There is no regex engine in `zoldrt`, so the pattern is a literal string
matched byte for byte.  Flags: `-i` (ASCII case-insensitive), `-v`
(invert), `-n` (line numbers), `-c` (count only).  With no file operand,
or `-`, standard input is searched.  Exit status follows POSIX: 0 when a
line is selected, 1 when none is, 2 on error.  Lines longer than 4 KiB
are processed in segments.
