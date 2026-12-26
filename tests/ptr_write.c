#include <stdio.h>
#include <string.h>
// 模拟 get_localsplus_counts：多指针参数 + 循环内写 *p
void gcount(const unsigned char *kinds, int n, int *pnlocals, int *pncell, int *pnfree) {
    int nl = 0, nc = 0, nf = 0;
    for (int i = 0; i < n; i++) {
        unsigned char k = kinds[i];
        if (k & 0x20) { nl++; if (k & 0x40) nc++; }
        else if (k & 0x40) nc++;
        else if (k & 0x80) nf++;
    }
    if (pnlocals) *pnlocals = nl;
    if (pncell) *pncell = nc;
    if (pnfree) *pnfree = nf;
}
int main(void){
    unsigned char kinds[64];
    int nl = -999, nc = -999, nf = -999;
    for (int trial = 0; trial < 3; trial++) {
        memset(kinds, 0x20, sizeof(kinds));
        int m = 40 + trial * 4;
        gcount(kinds, m, &nl, &nc, &nf);
        printf("m=%d nl=%d nc=%d nf=%d %s\n", m, nl, nc, nf, (nl==m && nc==0 && nf==0) ? "OK" : "BAD");
    }
    // 直接复刻 python 场景：48 个 0x20
    nl = -12345;
    memset(kinds, 0x20, sizeof(kinds));
    gcount(kinds, 48, &nl, &nc, &nf);
    printf("n=48: nl=%d (expect 48) %s\n", nl, nl==48?"OK":"BAD");
    return (nl != 48) * 9;
}
