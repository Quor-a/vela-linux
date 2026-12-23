// vela-linux 差分测试：每个测试 = 单个 asm 块（自包含加载/运算/存出）。
// qemu-aarch64-static = ground truth；vela-runtime = 模拟器。逐字节 diff。
#include <stdint.h>
#include <unistd.h>

#define N 64
static uint8_t out[N][16];
static uint64_t gout[4];

static uint8_t A[16] = {0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f,0x2f};
static uint8_t B[16] = {0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00};
static uint8_t C[16] = {0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33,0x33};
static uint8_t D[16] = {0xff,0x00,0x7f,0x80,0x01,0xfe,0x55,0xaa,0x10,0xef,0xc3,0x3c,0x66,0x99,0x05,0xfa};
static uint8_t E[16] = {0x12,0x34,0x56,0x78,0x9a,0xbc,0xde,0xf0,0x11,0x22,0x33,0x44,0x55,0x66,0x77,0x88};

#define T(i, code, ...) \
    asm volatile(code : : "r"(out[i]), "r"(A), "r"(B), "r"(C), "r"(D), "r"(E) : "memory", "x3")

int main(void) {
    // 模板：%0=out  %1=A  %2=B  %3=C  %4=D  %5=E
    T(0,  "ldr q2,[%2]\n\tldr q0,[%1]\n\tldr q4,[%3]\n\tbit v2.16b, v0.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(1,  "ldr q2,[%4]\n\tldr q0,[%1]\n\tldr q4,[%3]\n\tbit v2.16b, v0.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(2,  "ldr q2,[%2]\n\tldr q0,[%1]\n\tldr q4,[%3]\n\tbif v2.16b, v0.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(3,  "ldr q2,[%2]\n\tldr q0,[%1]\n\tldr q4,[%3]\n\tbsl v2.16b, v0.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(4,  "ldr q1,[%2]\n\tcmeq v2.16b, v1.16b, #0\n\tst1 {v2.16b},[%0]");
    T(5,  "ldr q5,[%4]\n\tcmeq v2.16b, v5.16b, #0\n\tst1 {v2.16b},[%0]");
    T(6,  "ldr q5,[%4]\n\tcmle v2.16b, v5.16b, #0\n\tst1 {v2.16b},[%0]");
    T(7,  "ldr q3,[%1]\n\tldr q0,[%1]\n\tcmeq v2.16b, v3.16b, v0.16b\n\tst1 {v2.16b},[%0]");
    T(8,  "ldr q3,[%1]\n\tldr q0,[%5]\n\tcmeq v2.16b, v3.16b, v0.16b\n\tst1 {v2.16b},[%0]");
    T(9,  "ldr q3,[%1]\n\tldr q0,[%5]\n\tcmhs v2.16b, v3.16b, v0.16b\n\tst1 {v2.16b},[%0]");
    T(10, "ldr q1,[%2]\n\tcmeq v2.16b, v1.16b, #0\n\tumaxp v5.16b, v2.16b, v2.16b\n\tst1 {v5.16b},[%0]");
    T(11, "ldr q5,[%4]\n\tumaxp v2.8h, v5.8h, v5.8h\n\tst1 {v2.16b},[%0]");
    T(12, "ldr q3,[%1]\n\tldr q4,[%3]\n\tldr q2,[%2]\n\tbit v2.16b, v3.16b, v4.16b\n\tshrn v5.8b, v2.8h, #4\n\tst1 {v5.16b},[%0]");
    T(13, "movi v2.16b, #0x33\n\tst1 {v2.16b},[%0]");
    T(14, "movi v2.8h, #0xf0\n\tst1 {v2.16b},[%0]");
    T(15, "movi v2.8h, #0x33\n\tbic v2.8h, #0xf0\n\tst1 {v2.16b},[%0]");
    T(16, "movi v2.8h, #0x33\n\tbic v2.8h, #0xf, lsl #8\n\tst1 {v2.16b},[%0]");
    T(17, "movi v2.4s, #0x33\n\tbic v2.4s, #0xf, lsl #8\n\tst1 {v2.16b},[%0]");
    T(18, "movi v2.4s, #0x33\n\tbic v2.4s, #0xf, lsl #24\n\tst1 {v2.16b},[%0]");
    T(19, "movi v2.4s, #0x33\n\torr v2.4s, #0xf\n\tst1 {v2.16b},[%0]");
    T(20, "mvni v2.4s, #0xf\n\tst1 {v2.16b},[%0]");
    T(21, "movi v2.4s, #0x33\n\tbic v2.4s, #0xf0, lsl #16\n\tst1 {v2.16b},[%0]");
    T(22, "ldr q5,[%4]\n\tfmov x3, d5\n\tstr x3, [%0]");
    T(23, "movz x3, #0x3344\n\tmovk x3, #0x1122, lsl #16\n\tmovk x3, #0x5566, lsl #32\n\tmovk x3, #0x7788, lsl #48\n\tfmov d2, x3\n\tst1 {v2.16b},[%0]");
    T(24, "fmov v2.4s, #0.5\n\tst1 {v2.16b},[%0]");
    T(25, "fmov v2.2d, #1.0\n\tst1 {v2.16b},[%0]");
    T(26, "ldr q5,[%4]\n\taddp v2.16b, v5.16b, v5.16b\n\tst1 {v2.16b},[%0]");
    T(27, "mov w3, #0x2f\n\tdup v2.16b, w3\n\tst1 {v2.16b},[%0]");
    T(28, "ldr q5,[%4]\n\tsshr v2.8b, v5.8b, #2\n\tst1 {v2.16b},[%0]");
    T(29, "ldr q5,[%4]\n\tushll v2.8h, v5.8b, #4\n\tst1 {v2.16b},[%0]");
    T(30, "ldr q5,[%4]\n\tldr q4,[%3]\n\tuaddl v2.8h, v5.8b, v4.8b\n\tst1 {v2.16b},[%0]");
    T(31, "ldr q5,[%4]\n\taddv b2, v5.16b\n\tst1 {v2.16b},[%0]");
    T(32, "ldr q5,[%4]\n\tumaxv b2, v5.16b\n\tst1 {v2.16b},[%0]");
    T(33, "ldr q5,[%4]\n\tldr q4,[%3]\n\tuaddl2 v2.8h, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(34, "ldr q5,[%4]\n\tshl v2.16b, v5.16b, #3\n\tst1 {v2.16b},[%0]");
    T(35, "ldr q3,[%1]\n\tldr q0,[%1]\n\tnop\n\tsub v2.16b, v3.16b, v0.16b\n\tst1 {v2.16b},[%0]");
    T(36, "ldr q5,[%4]\n\tcmgt v2.16b, v5.16b, #0\n\tst1 {v2.16b},[%0]");
    T(37, "ldr q5,[%4]\n\tcmge v2.16b, v5.16b, #0\n\tst1 {v2.16b},[%0]");
    T(38, "ldr q5,[%4]\n\tuminv b2, v5.16b\n\tst1 {v2.16b},[%0]");
    T(39, "ldr q5,[%4]\n\tcls v2.16b, v5.16b\n\tst1 {v2.16b},[%0]");
    T(40, "ldr q5,[%4]\n\tclz v2.16b, v5.16b\n\tst1 {v2.16b},[%0]");
    T(41, "ldr q5,[%4]\n\tldr q4,[%3]\n\tcmhi v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(42, "ldr q5,[%4]\n\tldr q4,[%3]\n\tcmtst v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(43, "ldr q5,[%4]\n\tldr q4,[%3]\n\tadd v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(44, "ldr q5,[%4]\n\tldr q4,[%3]\n\tuzp1 v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(45, "ldr q5,[%4]\n\tldr q4,[%3]\n\tzip1 v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(46, "ldr q5,[%4]\n\tldr q4,[%3]\n\ttrn1 v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(47, "ldr q5,[%4]\n\tldr q4,[%3]\n\teor v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(48, "ldr q5,[%4]\n\tldr q4,[%3]\n\tmovi v2.8h, #0\n\tsmlal v2.8h, v5.8b, v4.8b\n\tst1 {v2.16b},[%0]");
    T(49, "ldr q5,[%4]\n\tmovi v2.8h, #0x33\n\tuaddw v2.8h, v2.8h, v5.8b\n\tst1 {v2.16b},[%0]");
    T(50, "ldr q5,[%4]\n\tldr q4,[%3]\n\tumull v2.8h, v5.8b, v4.8b\n\tst1 {v2.16b},[%0]");
    T(51, "ldr q5,[%4]\n\tldr q4,[%3]\n\tsub v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(52, "ldr q5,[%4]\n\tldr q4,[%3]\n\tmul v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(53, "ldr q5,[%4]\n\tldr q4,[%3]\n\tuzp2 v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(54, "ldr q5,[%4]\n\tldr q4,[%3]\n\tzip2 v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(55, "ldr q5,[%4]\n\tldr q4,[%3]\n\ttrn2 v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(56, "ldr q5,[%4]\n\tldr q4,[%3]\n\taddp v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(57, "ldr q5,[%4]\n\tldr q4,[%3]\n\tuhadd v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(58, "ldr q5,[%4]\n\tldr q4,[%3]\n\turhadd v2.8h, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(59, "ldr q5,[%4]\n\tldr q4,[%3]\n\tumin v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(60, "ldr q5,[%4]\n\tldr q4,[%3]\n\tumax v2.16b, v5.16b, v4.16b\n\tst1 {v2.16b},[%0]");
    T(61, "ldr q5,[%4]\n\tldr q4,[%3]\n\tsubhn v2.8b, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(62, "ldr q5,[%4]\n\tldr q4,[%3]\n\traddhn v2.8b, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");
    T(63, "ldr q5,[%4]\n\tldr q4,[%3]\n\taddhn v2.8b, v5.8h, v4.8h\n\tst1 {v2.16b},[%0]");

    uint8_t dump[N * 16 + 32];
    for (int i = 0; i < N; i++)
        for (int j = 0; j < 16; j++) dump[i * 16 + j] = out[i][j];
    for (int i = 0; i < 4; i++) { uint64_t g = gout[i]; for (int j = 0; j < 8; j++) dump[N*16 + i*8 + j] = (g >> (8*j)) & 0xff; }
    if (write(1, dump, sizeof dump) < 0) return 1;
    return 0;
}
