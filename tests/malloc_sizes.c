#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(void){
  int bad = 0;
  // 对每个请求大小：分配、写满、校验、再分配邻居检查重叠
  for (size_t sz = 8; sz <= 4096; sz += 8) {
    void *a = malloc(sz), *b = malloc(64), *c = malloc(sz);
    if (!a || !b || !c) { printf("alloc fail sz=%zu\n", sz); return 1; }
    memset(a, 0xAA, sz); memset(c, 0xBB, sz); memset(b, 0xCC, 64);
    unsigned char *pa = a, *pc = c, *pb = b;
    for (size_t j=0;j<sz;j++) if (pa[j]!=0xAA) { printf("A corrupt sz=%zu j=%zu\n", sz, j); bad++; break; }
    for (size_t j=0;j<sz;j++) if (pc[j]!=0xBB) { printf("C corrupt sz=%zu j=%zu\n", sz, j); bad++; break; }
    for (int j=0;j<64;j++) if (pb[j]!=0xCC) { printf("B corrupt sz=%zu\n", sz); bad++; break; }
    free(a); free(b); free(c);
    if (bad > 4) break;
  }
  printf("malloc sizes: bad=%d\n", bad);
  return (bad!=0)*9;
}
