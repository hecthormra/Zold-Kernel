# ksh — native ZoldOS shell

Status: **implemented natively in Rust** (`user/src/bin/ksh.rs`, built by
`scripts/user-build.sh` into `/bin/ksh`).  It is a minimal POSIX-flavoured
shell: quoting/expansion, pipelines, redirection, control flow
(`if`/`for`/`while`/`case`), functions within a command chunk, `.`/`eval`/
`exec`, and builtins (`cd`, `echo`, `test`, `export`, `read`, `jail`, ...).
There is no job control or command substitution yet.  This recipe rebuilds
the same userland crate on a host; it is not needed for the default image.
