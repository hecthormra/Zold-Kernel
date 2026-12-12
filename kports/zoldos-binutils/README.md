# zoldos-binutils — assembler/linker tools (scaffold)

Status: **scaffold.**  Reserved for ZoldOS-native `as`/`ld`/`objdump`
(and friends).  The development host's GNU `ld.bfd` links the current
freestanding builds — there is intentionally no LLVM/LLD in the build —
but host binutils are not a ZoldOS package and are not in the image.
