# zoldos-binutils — native ELF inspection subset

Status: **implemented subset.**  One native Rust program
(`user/src/bin/elftools.rs`, freestanding `zoldrt`) installed under three
names selected by `argv[0]`:

- `nm [-a] <file>` — symbol listing (`value type name`, GNU letter
  conventions; null/FILE/SECTION symbols omitted like GNU nm).
- `readelf [-h] [-S] [-l] [-s] <file>` — ELF header, section headers,
  program headers, symbol tables.
- `objdump [-h] [-t] [-d] <file>` — section headers, symbol table, and a
  hex dump of allocatable executable sections.  `-d` is *not* a
  disassembler; there is no instruction decoder in this subset.

ELF64 little-endian only (the only object format this tree produces),
input bounded at 16 MiB via `mmap`.  `as`/`ld` are intentionally not
included: host `ld.bfd` still links current builds and is a development
dependency, not a shipped package.
