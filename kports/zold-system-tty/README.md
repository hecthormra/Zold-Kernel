# zold-system-tty — tty tools

Status: **implemented subset, natively in Rust**: `stty`
(`user/src/bin/stty.rs`) reads and writes the single console's termios state
through `TCGETS`/`TCSETS`.  `stty -a` prints the flag words, `raw`/`sane`
toggle raw mode and defaults, and `icanon`/`-icanon`/`echo`/`-echo` adjust
canonical input.  stdin read honours the resulting `ICANON`/`ECHO` bits.

Named baud-rate and per-line speed tables are not ported yet; there is one
global console rather than many ttys.
