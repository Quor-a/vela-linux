#include <stdio.h>
#include <string.h>
volatile unsigned long IN = 0x62732f6c61636f6cUL; // "local/sb"
volatile long SH0 = -32, SH1 = -40;

__attribute__((noinline)) unsigned long t_ushr8(unsigned long x){
  return x>>8;
}
__attribute__((noinline)) void t_dupushl(unsigned long x, long* tab, unsigned long* out){
  __asm__ volatile(
    "ldr q7, [%2]\n\t"
    "dup v0.2d, %1\n\t"
    "ushl v0.2d, v0.2d, v7.2d\n\t"
    "str q0, [%0]"
    : : "r"(out), "r"(x), "r"(tab) : "v0","q7","memory");
}
__attribute__((noinline)) void t_uzp1(unsigned long* a, unsigned long* b, unsigned long* out){
  __asm__ volatile(
    "ldr q1, [%1]\n\t"
    "ldr q2, [%2]\n\t"
    "uzp1 v1.4s, v1.4s, v2.4s\n\t"
    "str q1, [%0]"
    : : "r"(out), "r"(a), "r"(b) : "v1","v2","memory");
}
__attribute__((noinline)) void t_xtn(unsigned long* in, unsigned long* out){
  __asm__ volatile(
    "ldr d0, [%1]\n\t"
    "xtn v0.2s, v0.2d\n\t"
    "str d0, [%0]"
    : : "r"(out), "r"(in) : "v0","memory");
}
__attribute__((noinline)) void t_movlane(unsigned long* in, unsigned long* out){
  __asm__ volatile(
    "ldr q1, [%2]\n\t"
    "ldr d4, [%1]\n\t"
    "mov v1.d[1], v4.d[0]\n\t"
    "str q1, [%0]"
    : : "r"(out), "r"(in), "r"(in) : "v1","v4","memory");
}
__attribute__((noinline)) void t_fmov(unsigned long x, unsigned long* out){
  __asm__ volatile("fmov d0, %1\n\tstr d0, [%0]" : : "r"(out), "r"(x) : "v0","memory");
}
int main(){
  unsigned long x = IN;
  unsigned long o[4]; memset(o,0,sizeof o);

  printf("fmov d     : %016lx (exp %016lx)\n", (t_fmov(x,o),o[0]), x);
  printf("ushr #8    : %016lx (exp %016lx)\n", t_ushr8(x), x>>8);

  memset(o,0,sizeof o);
  long tab[2] = {(long)&SH0-0, 0}; tab[0]=SH0; tab[1]=SH1;
  long t2[2] = {SH0, SH1};
  t_dupushl(x, t2, o);
  printf("dup+ushl   : %016lx %016lx (exp %016lx %016lx)\n", o[0], o[1], x>>32, x>>40);

  // uzp1.4s: q1 = [s0..s3]=[AAAA BBBB CCCC DDDD] q2=[1111 2222 3333 4444]
  unsigned long q1 = 0xDDDDCCCCBBBBAAAAUL, q2 = 0x4444333322221111UL;
  memset(o,0,sizeof o);
  o[0]=q1; o[1]=q2;
  t_uzp1(o, o+1, o+2);
  printf("uzp1.4s    : %08x %08x %08x %08x (exp A C 1 3 -> %08x %08x %08x %08x)\n",
     (unsigned)o[2], (unsigned)(o[2]>>32), (unsigned)o[3], (unsigned)(o[3]>>32),
     0xBBBBAAAA, 0xDDDDCCCC, 0x22221111, 0x44443333);

  // xtn v0.2s from d = 0xAABBCCDDEEFF0011 -> s0 = EEFF0011, s1 = 0
  unsigned long din = 0xAABBCCDDEEFF0011UL;
  memset(o,0,sizeof o);
  o[0]=din;
  t_xtn(o, o+1);
  printf("xtn.2s     : %08x %08x (exp %08x %08x)\n", (unsigned)o[1], (unsigned)(o[1]>>32), 0xEEFF0011, 0);

  // mov v1.d[1] = d4: q1 = [7777 7777], d4 = 0x5555... -> q1 = [7777, 5555]
  memset(o,0,sizeof o);
  o[0]=0x7777777777777777UL; o[1]=0x5555555555555555UL;
  t_movlane(o+1, o);
  printf("mov.d[1]   : %016lx %016lx (exp lane0 7777 lane1 5555)\n", o[0], o[1]);
  return 0;
}
