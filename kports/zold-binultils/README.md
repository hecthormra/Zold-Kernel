# zold-binultils — assembler/linker tools (scaffold)

Status: **scaffold.**  This is the package name as requested
(`zold-binultils`); the earlier `zoldos-binutils` recipe reserves the same
slot.  Host GNU `ld.bfd` links the current builds and there is intentionally
no LLVM/LLD anywhere, but host binutils are a development dependency, not a
ZoldOS package, and nothing is shipped in the image yet.
