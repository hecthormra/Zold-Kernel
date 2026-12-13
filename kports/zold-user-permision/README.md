# zold-user-permision — user/permission admin

Status: **implemented.**  Package name recorded verbatim as requested.
Ships the native `id`, `chmod` and `chown` applets built from the `user/`
crate on top of the kernel credential model (`getuid`/`setuid` family,
per-file owners and permission checks in the compatibility layer) and
`zold-shadow` account data.  `chown` resolves group names through
`/etc/passwd` primary gids because there is no group database yet.
