#include <stdio.h>
#include <stdint.h>
#include <string.h>
// gcc 会向量化同样的计数模式
int count_locals(unsigned char *kinds, int n) {
    int nl = 0;
    for (int i = 0; i < n; i++)
        if (kinds[i] & 0x20) nl++;
    return nl;
}
int main(void){
    static unsigned char kinds[64];
    memset(kinds, 0x20, sizeof(kinds));
    int r48 = count_locals(kinds, 48);
    printf("n=48 -> %d (expect 48) %s\n", r48, r48==48?"OK":"BAD");
    // 混合
    for (int i=0;i<48;i++) kinds[i] = (i%4==0) ? 0x40 : 0x20;
    int rm = count_locals(kinds, 48);
    printf("mixed -> %d (expect 36) %s\n", rm, rm==36?"OK":"BAD");
    memset(kinds, 0x20, sizeof(kinds));
    int r47 = count_locals(kinds, 47);
    printf("n=47 -> %d %s\n", r47, r47==47?"OK":"BAD");
    memset(kinds, 0, sizeof(kinds));
    int r0 = count_locals(kinds, 48);
    printf("zeros -> %d (expect 0)\n", r0);
    return (r48!=48)*9;
}
