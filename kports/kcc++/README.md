# kcc++ — GCC C++ compiler (scaffold)

Status: **scaffold.**  Reserved for the GCC C++ front end targeting
`klibc`, built on top of the `kcc` package.  There is no C++ runtime in the
tree today; native ZoldOS programs are Rust (`user/`), and this recipe fails
loudly until a real port produces a running program in ring 3.
