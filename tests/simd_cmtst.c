#include <stdio.h>
#include <stdint.h>
#include <string.h>
// 精确复刻 python _PyCode_Validate 里内联 get_localsplus_counts 的向量化序列
static int vec_count(const unsigned char *kinds, int n) {
    // x1 = kinds, x21 = n, x3 = kinds base+0x20??  python: x3 = kinds obj->data?? 
    // 序列: x3 = kinds, x1 = n & ~15, x4 = x1 + x3, x2 = x3 + 0x20
    // 每轮: ldr q1,[x0,#32]??  python 里 x0 从 x3 开始每轮 +0x10?? 
    // 实际: movi v3.4s,#0; movi v5.16b,#0x20; movi v4.4s,#1
    // loop: ldr q1,[x0,#32]; add x0,x0,#16; cmtst v1.16b,v1.16b,v5.16b;
    //       sxtl v2.8h,v1.8b; sxtl2 v1.8h,v1.16b; sxtl2 v0.4s,v2.8h;
    //       and v0.16b,v4.16b,v0.16b; ssubw v0.4s,v0.4s,v2.4h;
    //       ssubw v0.4s,v0.4s,v1.4h; ssubw2 v0.4s,v0.4s,v1.8h;
    //       add v3.4s,v3.4s,v0.4s
    // 结束: addv s0,v3.4s; fmov w19,s0
    uint32_t acc = 0;
    const unsigned char *kk = kinds;
    __asm__ volatile(
      "movi v3.4s, #0\n\t"
      "movi v5.16b, #0x20\n\t"
      "movi v4.4s, #1\n\t"
      "0:\n\t"
      "ldr q1, [%0], #16\n\t"
      "cmtst v1.16b, v1.16b, v5.16b\n\t"
      "sxtl v2.8h, v1.8b\n\t"
      "sxtl2 v1.8h, v1.16b\n\t"
      "sxtl2 v0.4s, v2.8h\n\t"
      "and v0.16b, v4.16b, v0.16b\n\t"
      "ssubw v0.4s, v0.4s, v2.4h\n\t"
      "ssubw v0.4s, v0.4s, v1.4h\n\t"
      "ssubw2 v0.4s, v0.4s, v1.8h\n\t"
      "add v3.4s, v3.4s, v0.4s\n\t"
      "subs %1, %1, #16\n\t"
      "b.gt 0b\n\t"
      "addv s0, v3.4s\n\t"
      "fmov %w0, s0"
      : "+r"(acc), "+r"(kk)
      : "r"((long)n)
      : "v0","v1","v2","v3","v4","v5","cc","memory"
    );
    return (int)acc;
}
int main(void){
    static unsigned char kinds[64] __attribute__((aligned(64)));
    memset(kinds, 0x20, sizeof(kinds));
    int r = vec_count(kinds, 48);
    printf("vec n=48: %d (expect 48) %s\n", r, r==48?"OK":"BAD");
    memset(kinds, 0, sizeof(kinds));
    r = vec_count(kinds, 48);
    printf("vec zeros: %d (expect 0)\n", r);
    for (int i=0;i<48;i++) kinds[i] = (i%4==0) ? 0x40 : 0x20;
    r = vec_count(kinds, 48);
    printf("vec mixed: %d (expect 36)\n", r);
    memset(kinds, 0x20, sizeof(kinds));
    r = vec_count(kinds, 32);
    printf("vec n=32: %d (expect 32)\n", r);
    return (r != 32)*9;
}
