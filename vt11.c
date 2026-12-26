#include <stdio.h>
#include <string.h>
unsigned char S[64] __attribute__((aligned(64)));
unsigned int OUT[64];
__attribute__((aligned(64))) long tab[2] = {0, 56};
__attribute__((noinline)) void decode_test(unsigned char* x19, unsigned int* x1, long n, long* tabp){
  __asm__ volatile(
    "movi v5.4s, #0xff\n\t"
    "movi v6.2s, #0xff\n\t"
    "ldr q7, [%3]\n"
    "5:\n\t"
    "ldur x5, [%0]\n\t"
    "add %0, %0, #8\n\t"
    "fmov d0, x5\n\t"
    "ushr d4, d0, #8\n\t"
    "ushr d2, d0, #16\n\t"
    "ushr d3, d0, #24\n\t"
    "dup v0.2d, x5\n\t"
    "mov v1.d[1], v4.d[0]\n\t"
    "mov v2.d[1], v3.d[0]\n\t"
    "ushl v0.2d, v0.2d, v7.2d\n\t"
    "uzp1 v1.4s, v1.4s, v2.4s\n\t"
    "xtn v0.2s, v0.2d\n\t"
    "and v1.16b, v1.16b, v5.16b\n\t"
    "and v0.8b, v0.8b, v6.8b\n\t"
    "tst x5, #0x8080808080808080\n\t"
    "b.eq 6f\n\t"
    "sub %0, %0, #8\n\t"
    "b 7f\n"
    "6:\n\t"
    "str q1, [%1]\n\t"
    "str d0, [%1, #16]\n\t"
    "stp w3, w2, [%1, #24]\n\t"
    "add %1, %1, #32\n\t"
    "subs %2, %2, #8\n\t"
    "b.hi 5b\n"
    "7:\n"
    : "+r"(x19), "+r"(x1), "+r"(n)
    : "r"(tabp)
    : "memory","x5","x6","v0","v1","v2","d0","d2","d3","d4","q7","cc"
  );
}
int main(){
  const char *p = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
  memcpy(S, p, 61); memset(S+61,0,3);
  memset(OUT,0,sizeof OUT);
  decode_test(S+7, OUT+7, 40, tab);
  for (int i=0;i<48;i++) printf("%c", OUT[i]<128?OUT[i]:'?');
  printf("\nexpect: %s\n", p);
  return 0;
}
