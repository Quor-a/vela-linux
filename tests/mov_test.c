/* MOV 宽立即数（MOVZ/MOVN/MOVK，32/64 位，各 hw 档）对拍 */
#include <stdio.h>
#include <stdint.h>

static uint64_t r[16];

int main(void) {
    uint64_t v;
    int i = 0;
#define REC(...) do { asm volatile(__VA_ARGS__ : "=r"(v) : : "cc"); r[i++] = v; } while (0)

    REC("movz %0, #0x1234");
    REC("movz %0, #0x5678, lsl #16");
    REC("movz %0, #0x9abc, lsl #32");
    REC("movz %0, #0xdef0, lsl #48");
    REC("movn %0, #0x1234");
    REC("movn %0, #0x9000, lsl #16");
    REC("movn %0, #0x8000, lsl #32");
    REC("movn %0, #0xffff, lsl #48");
    REC("movz %0, #0x0000\n\tmovk %0, #0x6fff, lsl #16\n\tmovk %0, #0xffff");
    REC("movz %0, #0xffff\n\tmovk %0, #0x6fff, lsl #16");
    REC("movz w0, #0xffff\n\tmov %0, x0");
    REC("movn w0, #0x9000, lsl #16\n\tmov %0, x0");
    REC("movn w0, #0xffff\n\tmov %0, x0");
    REC("movz w0, #0x0000\n\tmovk w0, #0x6fff, lsl #16\n\tmovk w0, #0xffff\n\tmov %0, x0");
    REC("movn w0, #0x8000, lsl #16\n\tmov %0, x0"); /* hw=1, 32-bit */

    for (int k = 0; k < i; k++) printf("r[%d]=%016lx\n", k, r[k]);
    return 0;
}
