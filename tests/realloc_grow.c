#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(void){
  // 模拟 marshal r_ref：每次 +1 元素 realloc，校验所有历史
  size_t n = 0;
  void **v = NULL;
  for (int i = 0; i < 300; i++) {
    n = i + 1;
    v = realloc(v, n * sizeof(void*));
    v[i] = (void*)(long)(0xABCD0000 + i);
    for (int k = 0; k <= i; k++) {
      if ((long)v[k] != 0xABCD0000L + k) {
        printf("BAD i=%d k=%d val=%lx\n", i, k, (long)v[k]);
        return 9;
      }
    }
  }
  printf("grow-realloc OK\n");
  // 大块版：元素 64B 结构
  n = 0;
  unsigned char *p = NULL;
  for (int i = 0; i < 300; i++) {
    n = (i + 1) * 64;
    p = realloc(p, n);
    memset(p + i * 64, i & 0xFF, 64);
    for (int k = 0; k <= i; k++) {
      for (int j = 0; j < 64; j++) {
        if (p[k * 64 + j] != (unsigned char)(k & 0xFF)) {
          printf("BAD64 i=%d k=%d j=%d\n", i, k, j);
          return 9;
        }
      }
    }
  }
  printf("grow64-realloc OK\n");
  return 0;
}
