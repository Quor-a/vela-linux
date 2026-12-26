#include <stdio.h>
#include <string.h>
unsigned char S[128] __attribute__((aligned(64)));
unsigned int OUT[128];
unsigned long DBG[5][16];
__attribute__((aligned(64))) long tab[2] = {-32, -40};
__attribute__((noinline)) void decode_test(unsigned char* x6, unsigned int* x1, long cnt, long* tabp, unsigned long* dbg){
  __asm__ volatile(
    "movi v5.4s, #0xff\n\t"
    "movi v6.2s, #0xff\n\t"
    "ldr q7, [%3]\n"
    "5:\n\t"
    "ldur x5, [%0, #-8]\n\t"
    "fmov d0, x5\n\t"
    "fmov d1, x5\n\t"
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
    "ubfx x3, x5, #48, #8\n\t"
    "lsr x2, x5, #56\n\t"
    "str q0, [%4]\n\t"
    "str q1, [%4, #16]\n\t"
    "str q7, [%4, #32]\n\t"
    "str q2, [%4, #48]\n\t"
    "str d0, [%4, #64]\n\t"
    "str q1, [%1]\n\t"
    "str d0, [%1, #16]\n\t"
    "stp w3, w2, [%1, #24]\n\t"
    "add %1, %1, #32\n\t"
    "add %4, %4, #80\n\t"
    "add %0, %0, #8\n\t"
    "subs %2, %2, #1\n\t"
    "b.hi 5b\n"
    : "+r"(x6), "+r"(x1), "+r"(cnt)
    : "r"(tabp), "r"(dbg)
    : "memory","x2","x3","x5","v0","v1","v2","d0","d1","d2","d3","d4","q7","cc"
  );
}
int main(){
  const char *p = "n:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/usr/games";
  int len = strlen(p);
  memcpy(S, p, len); memset(S+len,0,8);
  memset(OUT,0,sizeof OUT);
  memset(DBG,0,sizeof DBG);
  int start = 7;
  int iters = (len+1-start)/8;
  decode_test(S+start+8, OUT+start, iters, tab, &DBG[0][0]);
  for (int i=0;i<10;i++) printf("%d: x5=%016lx q0=%016lx%016lx q1=%016lx%016lx q2=%016lx%016lx q7=%016lx%016lx d0=%016lx\n",
     i, DBG[i][0], DBG[i][4],DBG[i][3], DBG[i][6],DBG[i][5], DBG[i][8],DBG[i][7], DBG[i][10],DBG[i][9], DBG[i][8]);
  for (int i=0;i<48;i++) printf("%c", OUT[i]<128?OUT[i]:'?');
  printf("\n");
  return 0;
}
