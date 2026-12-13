# zold-shadow — account database and login

Status: **implemented authentication subset, natively in Rust**:

- `login` (`user/src/bin/login.rs`) reads `/etc/shadow`, verifies
  `$6$[rounds=N$]salt$digest` hashes with the in-tree SHA-512-crypt
  implementation (`user/src/sha512crypt.rs`, cross-checked against
  `openssl passwd -6` by `user/tests/sha512crypt.rs`), hides password echo
  through termios, and execs the shell after three failures.
- The package ships a locked-root skeleton (`root:!`) so a fresh image is
  fail-closed; set `ZOLD_ROOT_HASH='$6$...'` when running
  `scripts/user-build.sh` to enable logins.

Still blocked: user/group administration (`useradd`, `passwd`, permission
changes) needs a real kernel uid/gid model — today `getuid`/`getgid` return
0, so login authenticates an account but does not switch credentials.  The
`zold-user-permision` package remains a scaffold for that reason.
