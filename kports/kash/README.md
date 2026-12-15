# kash — bash-flavoured shell

Implemented as a launcher over the native `ksh` engine
(`user/src/bin/ksh.rs`).  The ksh binary selects flavor 2 from `argv[0]`
(or the exported `SHELL_FLAVOR=kash`), which changes the prompt to
`kash>`.  Language compatibility is that of the native ksh; this package
is the requested name/personality, not a bash port.
