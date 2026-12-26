#include <stdio.h>
#include <string.h>
#include <stdlib.h>
int main(void){
  // 对每个长度，patterned memcpy 后校验
  size_t max = 4096;
  unsigned char *src = malloc(max+64), *dst = malloc(max+64);
  for (size_t i=0;i<max+64;i++) src[i] = (unsigned char)(i*37+11);
  int bad = 0;
  for (size_t len=1; len<=max; len++) {
    memcpy(dst, src, len);
    for (size_t j=0;j<len;j++) {
      if (dst[j] != src[j]) {
        if (bad < 8) printf("LEN=%zu first-bad j=%zu dst=%02x exp=%02x\n", len, j, dst[j], src[j]);
        bad++; break;
      }
    }
  }
  printf("memcpy lens 1..%zu: bad=%d\n", max, bad);
  // memmove 重叠
  bad = 0;
  for (size_t len=1; len<=1024; len+=3) {
    unsigned char *b = malloc(len*2+32);
    for (size_t i=0;i<len*2+32;i++) b[i] = (unsigned char)(i*17+3);
    memmove(b+len, b, len);
    for (size_t j=0;j<len;j++) if (b[len+j] != (unsigned char)((j*17+3))) { bad++; break; }
    free(b);
  }
  printf("memmove: bad=%d\n", bad);
  return (bad!=0)*9;
}
