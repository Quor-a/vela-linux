#include <stdio.h>
#include <stdlib.h>
#include <string.h>
// 模拟 tok_mode / marshal ref：小结构数组反复 realloc
struct S { long a,b,c,d,e,f,g; char tag[8]; };
int main(void){
  size_t cap = 1;
  struct S *st = malloc(cap * sizeof(struct S));
  memset(&st[0], 0, sizeof(struct S));
  for (int i = 0; i < 500; i++) {
    if ((size_t)(i+1) > cap) { cap = i+1; st = realloc(st, cap * sizeof(struct S)); }
    struct S *p = &st[i];
    p->a = 0x1000+i; p->b = 0x2000+i; p->c=i; p->d=-i; p->e=0x5555; p->f=0xAAAA; p->g=i*7;
    snprintf(p->tag, 8, "t%d", i);
    // 回校所有之前的元素
    for (int k = 0; k <= i; k++) {
      struct S *q = &st[k];
      if (q->a != 0x1000+k || q->b != 0x2000+k || q->g != (long)k*7 || strncmp(q->tag, "t", 1) != 0) {
        printf("BAD at elem %d checking %d: a=%lx b=%lx g=%lx tag=%s\n", i, k, q->a, q->b, q->g, q->tag);
        return 9;
      }
    }
  }
  printf("struct-realloc OK\n");
  return 0;
}
