# sed — native stream editor subset

Status: **implemented subset, natively in Rust** (`user/src/bin/sed.rs`).
Patterns and replacements are literal strings (no regex engine exists in
`zoldrt`).  Commands separated by `;`: `s/pat/repl/[gp]`, `d`, `p`, each
with an optional line-number address.  In replacements `&` is the matched
text, `\&` a literal ampersand and `\\` a literal backslash.  Flags:
`-n` and repeatable `-e`.  Lines are limited to 4 KiB.
