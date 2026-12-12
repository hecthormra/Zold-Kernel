# kinit — native init

Status: **implemented natively in Rust** (`user/src/bin/kinit.rs`, built
by `scripts/user-build.sh` into `/bin/kinit`).  It runs the numbered
scripts in `/etc/kinit.d` with `/bin/ksh` in name order and continues
even if one fails.  The scripts themselves are the `kinit-rc` package;
templates live in `kinit-scripts`.
