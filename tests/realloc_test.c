#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(void){
  // 模拟 marshal ref 表：指针数组反复 realloc 扩容
  size_t cap = 8;
  void **v = malloc(cap * sizeof(void*));
  for (int i = 0; i < 10000; i++) {
    if ((size_t)i >= cap) { cap *= 2; v = realloc(v, cap * sizeof(void*)); }
    v[i] = malloc(16);
    memset(v[i], 0x41, 16);
  }
  // 校验
  int bad = 0;
  for (int i = 0; i < 10000; i++) {
    unsigned char *p = (unsigned char*)v[i];
    for (int j = 0; j < 16; j++) if (p[j] != 0x41) { bad++; break; }
  }
  printf("realloc test: bad=%d\n", bad);
  // 大块 realloc 收缩/扩张
  char *q = malloc(1000); memset(q, 0x42, 1000);
  q = realloc(q, 100000);
  bad = 0;
  for (int i = 0; i < 1000; i++) if (q[i] != 0x42) { bad++; }
  printf("big realloc: bad=%d\n", bad);
  return (bad != 0) * 9;
}
