// vela-linux 差分测试：本轮新增指令（SSRA/USRA、SRSHR/URSHR、SQSHL/UQSHL imm+reg、
// SQRSHL/UQRSHL、SSHL/USHL、FMAXP/FMINP/FMAXNMP/FMINNMP、FRINTx、INS elem、FCSEL 修复、FCCMP、XAR）
#include <stdint.h>
#include <unistd.h>

#define N 48
static uint8_t out[N][16];

static uint8_t A[16] = {0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f};
static uint8_t B[16] = {0};
static uint8_t C[16] = {0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33};
static uint8_t D[16] = {0xff,0x00,0x7f,0x80,0x01,0xfe,0x55,0xaa,0x10,0xef,0xc3,0x3c,0x66,0x99,0x05,0xfa};
static uint8_t E[16] = {0x12,0x34,0x56,0x78,0x9a,0xbc,0xde,0xf0,0x11,0x22,0x33,0x44,0x55,0x66,0x77,0x88};

#define T(i, code, ...) \
    asm volatile(code : : "r"(out[i]), "r"(A), "r"(B), "r"(C), "r"(D), "r"(E) : "memory", "x3", "x4", "x5", "v0", "v1", "v2", "v3", "v4", "v5")

int main(void) {
    // %0=out %1=A %2=B %3=C %4=D %5=E
    T(0,  "ldr q5,[%4]\n\tmovi v2.2d, #0\n\tusra v2.2d, v5.2d, #4\n\tst1 {v2.16b},[%0]");
    T(1,  "ldr q5,[%4]\n\tmovi v2.8h, #0x11\n\tssra v2.8h, v5.8h, #3\n\tst1 {v2.16b},[%0]");
    T(2,  "ldr q5,[%4]\n\tsrshr v2.8h, v5.8h, #4\n\tst1 {v2.16b},[%0]");
    T(3,  "ldr q5,[%4]\n\turshr v2.8b, v5.8b, #1\n\tst1 {v2.16b},[%0]");
    T(4,  "ldr q5,[%4]\n\tsqshl v2.8h, v5.8h, #10\n\tst1 {v2.16b},[%0]");
    T(5,  "ldr q5,[%4]\n\tuqshl v2.8b, v5.8b, #6\n\tst1 {v2.16b},[%0]");
    T(6,  "ldr q5,[%4]\n\tldr q4,[%3]\n\tsshl v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(7,  "ldr q5,[%4]\n\tldr q4,[%3]\n\tushl v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(8,  "ldr q5,[%4]\n\tldr q4,[%3]\n\tsqshl v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");
    T(9,  "movi v2.4s, #0\n\tldr q5,[%4]\n\tldr q4,[%3]\n\tuqrshl v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");
    T(10, "movi v2.8h, #0\n\tldr q5,[%4]\n\tldr q4,[%2]\n\tsqrshl v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(11, "ldr q5,[%4]\n\tldr q4,[%3]\n\tfmaxp v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");
    T(12, "ldr q5,[%4]\n\tldr q4,[%3]\n\tfminp v2.2d, v5.2d, v4.2d\n\tst1 {v2.16b},[%0]");
    T(13, "ldr q5,[%4]\n\tldr q4,[%3]\n\tfminnmp v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");
    T(14, "ldr q5,[%4]\n\tldr q4,[%3]\n\tfmaxnmp v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");
    T(15, "ldr q5,[%4]\n\tfrinta v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(16, "ldr q5,[%4]\n\tfrintn v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(17, "ldr q5,[%4]\n\tfrintz v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(18, "ldr q5,[%4]\n\tfrintm v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(19, "ldr q5,[%4]\n\tfrintp v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(20, "ldr q5,[%4]\n\tfrinti v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(21, "ldr q5,[%4]\n\tfrintx v2.4s, v5.4s\n\tst1 {v2.16b},[%0]");
    T(22, "ldr q5,[%4]\n\tldr q4,[%3]\n\tfmaxp v2.2d, v5.2d, v4.2d\n\tst1 {v2.16b},[%0]");
    T(23, "ldr q5,[%4]\n\tins v2.b[3], v5.b[7]\n\tst1 {v2.16b},[%0]");
    T(24, "ldr q5,[%4]\n\tins v2.h[2], v5.h[5]\n\tst1 {v2.16b},[%0]");
    T(25, "ldr q5,[%4]\n\tins v2.s[1], v5.s[3]\n\tst1 {v2.16b},[%0]");
    T(26, "ldr q5,[%4]\n\tins v2.d[1], v5.d[0]\n\tst1 {v2.16b},[%0]");
    T(27, "movz w3, #0x3c00\n\tfmov h0, w3\n\tmovz w3, #0xbc00\n\tfmov h1, w3\n\tcmp w3, #0\n\tfcsel h2, h0, h1, gt\n\tumov w3, v2.h[0]\n\tstrh w3, [%0]");
    T(28, "fmov s0, #1.0\n\tfmov s1, #2.0\n\tcmp w3, #2\n\tfcsel s2, s0, s1, gt\n\tst1 {v2.16b},[%0]");
    T(29, "fmov d0, #1.5\n\tfmov d1, #-0.25\n\tcmp w3, #1\n\tfcsel d2, d0, d1, le\n\tst1 {v2.16b},[%0]");
    T(30, "fmov s0, #1.0\n\tfmov s1, #2.0\n\tmov w3, #2\n\tcmp w3, #2\n\tfccmp s0, s1, #2, eq\n\tcset x4, lt\n\tstr x4, [%0]");
    T(31, "fmov s0, #1.0\n\tfmov s1, #2.0\n\tmov w3, #1\n\tcmp w3, #1\n\tfccmp s0, s1, #12, ne\n\tcset x4, gt\n\tcset x5, hi\n\tstr x4, [%0]\n\tstr x5, [%0, #8]");
    T(32, "movz w3, #0x3c00\n\tfmov h0, w3\n\tmovz w3, #0xbc00\n\tfmov h1, w3\n\tcmp w3, #2\n\tfccmp h0, h1, #0, eq\n\tcset x4, lt\n\tstr x4, [%0]");
    T(33, "ldr q5,[%4]\n\tldr q4,[%3]\n\txar v2.2d, v5.2d, v4.2d, #5\n\tst1 {v2.16b},[%0]");
    T(34, "movi v2.16b, #0\n\tldr q5,[%4]\n\tusra v2.16b, v5.16b, #3\n\tst1 {v2.16b},[%0]");
    T(35, "ldr q5,[%4]\n\tldr q4,[%3]\n\tfminnmp v2.2d, v5.2d, v4.2d\n\tst1 {v2.16b},[%0]");
    T(36, "movi v2.4s, #0\n\tldr q5,[%4]\n\tldr q4,[%3]\n\tssra v2.4s, v5.4s, #7\n\tst1 {v2.16b},[%0]");
    T(37, "ldr q5,[%4]\n\tsqshl v2.2d, v5.2d, #62\n\tst1 {v2.16b},[%0]");
    T(38, "ldr q5,[%4]\n\tuqshl v2.8h, v5.8h, #15\n\tst1 {v2.16b},[%0]");
    T(39, "ldr q5,[%4]\n\tldr q4,[%3]\n\tuqrshl v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(40, "ldr q5,[%4]\n\tsrshr v2.2d, v5.2d, #33\n\tst1 {v2.16b},[%0]");
    T(41, "movi v2.4s, #0x40\n\tldr q5,[%4]\n\tmovi v2.4s, #0x40\n\tusra v2.4s, v5.4s, #17\n\tst1 {v2.16b},[%0]");
    T(42, "ldr q5,[%4]\n\tldr q4,[%3]\n\tfmaxnmp v2.2d, v5.2d, v4.2d\n\tst1 {v2.16b},[%0]");
    T(43, "ldr q5,[%4]\n\tldr q4,[%3]\n\txar v2.2d, v5.2d, v4.2d, #63\n\tst1 {v2.16b},[%0]");
    T(44, "fmov s0, #1.0\n\tfmov s1, #2.0\n\tmov w3, #1\n\tcmp w3, #1\n\tfccmp s0, s1, #5, ne\n\tcset x4, eq\n\tstr x4, [%0]");
    T(45, "ldr q5,[%4]\n\tldr q4,[%3]\n\tfminp v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");
    T(46, "ldr q5,[%4]\n\tldr q4,[%3]\n\tsqshl v2.8b, v5.8b, v4.8b\n\tst1 {v2.16b},[%0]");
    T(47, "movi v2.4s, #0\n\tldr q5,[%4]\n\tldr q4,[%2]\n\tsqrshl v2.4s, v5.4s, v4.4s\n\tst1 {v2.16b},[%0]");

    uint8_t dump[N * 16];
    for (int i = 0; i < N; i++)
        for (int j = 0; j < 16; j++) dump[i * 16 + j] = out[i][j];
    if (write(1, dump, sizeof dump) < 0) return 1;
    return 0;
}
