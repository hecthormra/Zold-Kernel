/* _start shim: Linux enters with rsp -> argc, argv[], 0, envp[], 0.
 * Forward argc/argv/envp to main(argc, argv, envp), align the stack
 * to 16 bytes for the C ABI, exit with main's return value. */
    .text
    .globl _start
    .type _start, @function
_start:
    mov (%rsp), %rdi
    lea 8(%rsp), %rsi
    lea 16(%rsp,%rdi,8), %rdx
    and $-16, %rsp
    call main
    mov %eax, %edi
    mov $60, %eax
    syscall
    .size _start, .-_start
