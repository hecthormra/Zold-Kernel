/* Proof program for klibc: built by the klibc recipe, expected to run
 * in ring 3 under ZoldOS (and on the host) printing one line. */
#include "klibc.h"

int main(int argc, char **argv, char **envp) {
    (void)argc; (void)argv; (void)envp;
    kputs("klibc: hello from C");
    return 0;
}
