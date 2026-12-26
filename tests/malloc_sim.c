// 模拟 python compile 的 malloc 模式：大量中小块分配+释放+少量长命块
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    void *keep[64];
    int nk = 0;
    unsigned long total = 0;
    for (int round = 0; round < 200; round++) {
        // 短命块：随机 size 16..4096
        for (int i = 0; i < 500; i++) {
            size_t sz = 16 + (i * 2654435761u) % 4080;
            void *p = malloc(sz);
            if (p) { memset(p, 7, sz < 32 ? sz : 32); total += sz; }
            free(p);
        }
        // 长命块少量累积
        if (nk < 64) {
            keep[nk++] = malloc(64 + round * 8);
        }
        // 中命块：跨轮存活
        for (int i = 0; i < 50; i++) {
            void *p = malloc(128 + (i % 7) * 64);
            free(p);
        }
    }
    printf("MALLOC_OK total=%lu keep=%d\n", total % 1000000007, nk);
    return 0;
}
