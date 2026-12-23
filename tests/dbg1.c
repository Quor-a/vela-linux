#include <stdint.h>
#include <unistd.h>
#define NC 12
static uint8_t out[NC][16];
#define T(i, code) asm volatile(code : : "r"(out[i]) : "memory", "x3", "x4", "x5", "v0", "v1", "v2", "v3", "v4", "v5")
int main(void) {
    T(0, "fmov s0, #1.5\n\tdup v5.4s, v0.s[0]\n\tfrintm v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(1, "fmov s0, #1.5\n\tdup v5.4s, v0.s[0]\n\tfrintz v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(2, "fmov s0, #2.0\n\tdup v5.4s, v0.s[0]\n\tfmov s1, #4.0\n\tdup v4.4s, v1.s[0]\n\tfmaxp v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");
    T(3, "fmov s0, #2.0\n\tdup v5.4s, v0.s[0]\n\tfmov s1, #4.0\n\tdup v4.4s, v1.s[0]\n\tfminnmp v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");
    T(4, "movz w3, #0x5555\n\tmovk w3, #0xcccc, lsl #16\n\tdup v5.2d, x3\n\tmovz w3, #0x1111\n\tmovk w3, #0x2222, lsl #16\n\tdup v4.2d, x3\n\txar v2.2d, v5.2d, v4.2d, #5\n\tst1 {v2.16b},[%0]");
    T(5, "movi v5.16b, #0x2f\n\tmovi v4.16b, #0\n\tusra v2.16b, v5.16b, #3\n\tst1 {v2.16b},[%0]");
    T(6, "movi v5.16b, #0xf0\n\tsrshr v2.16b, v5.16b, #2\n\tst1 {v2.16b},[%0]");
    T(7, "movi v5.16b, #0x33\n\tsqshl v2.2d, v5.2d, #56\n\tst1 {v2.16b},[%0]");
    T(8, "movi v5.8h, #0\n\tmovi v4.8h, #0x33\n\tsshl v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(10, "fmov s0, #1.5\n\tdup v5.4s, v0.s[0]\n\tfrinti v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(11, "fmov s0, #1.5\n\tdup v5.4s, v0.s[0]\n\tfrintx v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    uint8_t dump[NC*16];
    for (int i=0;i<NC;i++) for(int j=0;j<16;j++) dump[i*16+j]=out[i][j];
    if (write(1, dump, sizeof dump)<0) return 1;
    return 0;
}
