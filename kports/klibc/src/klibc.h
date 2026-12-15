/* klibc - minimal freestanding C library for ZoldOS.
 *
 * Scope (honest subset, v0.2.0): raw Linux-x86_64 syscalls used by the
 * native tools (read/write/openat/close/exit/fork/execve/wait4/mmap/
 * brk), string/memory helpers, and a _start that forwards argc/argv/
 * envp to main().  No stdio buffering, no malloc arena beyond brk.
 * Programs are static ET_EXEC with no PT_INTERP, exactly like the
 * Rust zoldrt binaries.
 */
#ifndef KLIBC_H
#define KLIBC_H

typedef unsigned long size_t;
typedef long ssize_t;

#define NULL ((void *)0)

/* syscall numbers (x86_64) */
#define SYS_read    0
#define SYS_write   1
#define SYS_close   3
#define SYS_mmap    9
#define SYS_munmap  11
#define SYS_brk     12
#define SYS_fork    57
#define SYS_execve  59
#define SYS_exit    60
#define SYS_wait4   61
#define SYS_openat  257

static inline long __syscall3(long n, long a, long b, long c) {
    long ret;
    __asm__ volatile ("syscall" : "=a"(ret) : "a"(n), "D"(a), "S"(b), "d"(c)
                      : "rcx", "r11", "memory");
    return ret;
}
static inline long __syscall6(long n, long a, long b, long c, long d, long e, long f) {
    long ret;
    register long r4 __asm__ ("r10") = d;
    register long r5 __asm__ ("r8") = e;
    register long r6 __asm__ ("r9") = f;
    __asm__ volatile ("syscall" : "=a"(ret) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r4), "r"(r5), "r"(r6)
                      : "rcx", "r11", "memory");
    return ret;
}

static inline ssize_t kread(int fd, void *buf, size_t len) {
    return (ssize_t)__syscall3(SYS_read, fd, (long)buf, (long)len);
}
static inline ssize_t kwrite(int fd, const void *buf, size_t len) {
    return (ssize_t)__syscall3(SYS_write, fd, (long)buf, (long)len);
}
static inline int kclose(int fd) { return (int)__syscall3(SYS_close, fd, 0, 0); }
static inline void kexit(int code) { __syscall3(SYS_exit, code, 0, 0); __builtin_unreachable(); }

static inline size_t kstrlen(const char *s) { size_t n = 0; while (s[n]) n++; return n; }
static inline char *kstrcpy(char *d, const char *s) { size_t i = 0; while ((d[i] = s[i]) != 0) i++; return d; }
static inline int kstrcmp(const char *a, const char *b) {
    while (*a && *a == *b) { a++; b++; }
    return (int)(unsigned char)*a - (int)(unsigned char)*b;
}
static inline void *kmemcpy(void *d, const void *s, size_t n) {
    unsigned char *dd = (unsigned char *)d; const unsigned char *ss = (const unsigned char *)s;
    for (size_t i = 0; i < n; i++) dd[i] = ss[i];
    return d;
}
static inline void *kmemset(void *d, int c, size_t n) {
    unsigned char *dd = (unsigned char *)d;
    for (size_t i = 0; i < n; i++) dd[i] = (unsigned char)c;
    return d;
}
static inline int kputs(const char *s) {
    long n = (long)kstrlen(s);
    long w = 0;
    while (w < n) { long r = kwrite(1, s + w, (size_t)(n - w)); if (r <= 0) return -1; w += r; }
    kwrite(1, "\n", 1);
    return 0;
}

#endif
