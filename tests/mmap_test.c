#include <stdio.h>
#include <fcntl.h>
#include <string.h>
#include <unistd.h>
#include <sys/mman.h>
int main(void) {
    int fd = open("/lib/libc.so.6", O_RDONLY);
    if (fd < 0) { printf("open fail\n"); return 1; }
    char pre[100], pre2[100];
    pread(fd, pre, 100, 0);
    pread(fd, pre2, 100, 0x19d000);
    // 匿名 reserve + MAP_FIXED 文件映射（模拟 ld.so）
    size_t total = 0x200000;
    void *base = mmap(NULL, total, PROT_NONE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    void *fx = mmap(base + 0x1000, 0x100000, PROT_READ|PROT_EXEC, MAP_PRIVATE|MAP_FIXED, fd, 0);
    void *fx2 = mmap(base + 0x110000, 0x1000, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_FIXED, fd, 0x19d000);
    printf("base=%p fx=%p\n", base, fx);
    printf("hdr=%d seg=%d off_ok=%d\n", memcmp(fx, pre, 100) == 0, memcmp(fx2, pre2, 100) == 0, ((char*)fx)[0x40] == pre[0x40]);
    munmap(base, total);
    close(fd);
    return 0;
}
