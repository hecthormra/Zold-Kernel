# zold-shadow — account database (scaffold)

Status: **scaffold.**  Reserved for the `/etc/passwd` + `/etc/shadow`
account database and its tools.  The kernel and compat layer are currently
single-user (`getuid`/`getgid` return 0), so there is no permission model
to protect yet; this recipe fails loudly until one exists.
