# zold-user-permision — user/permission admin (scaffold)

Status: **scaffold.**  Package name recorded verbatim as requested.
Reserved for user/permission administration helpers on top of
`zold-shadow`.  Blocked on a real kernel uid/gid model (today `getuid`
and `getgid` return 0), so it fails loudly instead of faking permission
checks.
