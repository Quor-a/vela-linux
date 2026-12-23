#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
static uint64_t A = 0xaa55fe01807f00ffULL, B = 0xfa0599663cc3ef10ULL;
#define CASE(n, setup, ins) { uint64_t o[2] = {0,0}; \
    __asm__ volatile(setup "\n\t" ins "\n\tst1 {v2.16b}, [%0]" :: "r"(o), "r"(&A), "r"(&B) : "memory"); \
    printf("case %d %016llx%016llx\n", n, (unsigned long long)o[1], (unsigned long long)o[0]); }
int main(void) {
    setbuf(stdout, 0);
    CASE(1, "movi v2.16b, #0\n\tldr q5, [%1]\n\tldr q4, [%2]", "umlal v2.2d, v5.2s, v4.s[1]")
    CASE(2, "movi v2.16b, #0\n\tldr q5, [%1]\n\tldr q4, [%2]", "umlal2 v2.2d, v5.4s, v4.s[2]")
    CASE(3, "movi v2.16b, #0\n\tldr q5, [%1]\n\tldr q4, [%2]", "smlal v2.2d, v5.2s, v4.s[1]")
    CASE(4, "movi v2.16b, #0\n\tldr q5, [%1]\n\tldr q4, [%2]", "umlsl v2.2d, v5.2s, v4.s[1]")
    {
        uint64_t *p = (uint64_t *)calloc(64, 8);
        register uint64_t *q20 asm("x20") = p + 32;
        register uint64_t x2v asm("x2") = 0x5a5a5a5a5a5a5a5aULL;
        /* stlur x2, [x20, #-117] → p[32-15] = p[17] */
        __asm__ volatile(".word 0xD918B282" ::: "memory");
        printf("case 5 %016llx\n", (unsigned long long)p[17]);
        /* ldlur x3, [x20, #-117] */
        register uint64_t x3v asm("x3");
        __asm__ volatile(".word 0xD958B283" ::: "memory");
        printf("case 6 %016llx\n", (unsigned long long)x3v);
        return 0;
    }
}
