// 分离 ALU / 内存 / SIMD memset 微基准
#include <stdio.h>
#include <string.h>

volatile unsigned long sink;

__attribute__((noinline)) unsigned long alu_test(int n) {
    unsigned long a = 1, b = 3, c = 0;
    for (int i = 0; i < n; i++) {
        a = a * 6364136223846793005ULL + 1442695040888963407ULL;
        b ^= a >> 7;
        c += (a + b) % 65521;
        if ((a & 0x100000) == 0) c++;
    }
    return c;
}

char buf[1 << 20];

__attribute__((noinline)) unsigned long mem_test(int n) {
    unsigned long s = 0;
    for (int i = 0; i < n; i++) {
        int off = (i * 64) % ((1 << 20) - 64);
        memset(buf + off, i & 0xff, 64);
        s += buf[(i * 97) % (1 << 20)];
    }
    return s;
}

int main(void) {
    sink = alu_test(2000000);
    printf("ALU_DONE %lu\n", sink);
    sink = mem_test(40000);
    printf("MEM_DONE %lu\n", sink);
    return 0;
}
