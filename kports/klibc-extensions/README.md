# klibc-extensions — GCC extensions for klibc (scaffold)

Status: **scaffold.**  Reserved for the GCC-facing extension headers and
support files that sit on top of `klibc` (the Musl port).  It depends on
`klibc` and on a working `kcc` toolchain, neither of which is ported yet,
so its build script fails loudly instead of producing empty payloads.
