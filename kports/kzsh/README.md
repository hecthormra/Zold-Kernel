# kzsh — zsh-flavoured shell

Implemented as a launcher over the native `ksh` engine
(`user/src/bin/ksh.rs`).  The ksh binary selects flavor 1 from `argv[0]`
(or the exported `SHELL_FLAVOR=kzsh`), which changes the prompt to
`kzsh>`.  Language compatibility is that of the native ksh; this package
is the requested name/personality, not a zsh port.
