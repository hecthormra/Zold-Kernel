# kcc — GCC compiler (scaffold)

Status: **scaffold.**  The intention is a GCC-based `kcc` targeting
`klibc`, built from sources fetched by `kpkg`.  Today the tree is built by
the host GCC/binutils (`ld.bfd`); that toolchain is a build dependency of
the development host and is deliberately **not** part of the ZoldOS image.
The recipe stays empty until a real GCC port exists and can be proven to
produce a running program in ring 3.
