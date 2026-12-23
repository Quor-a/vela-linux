// ISA 有效性 harness：在 qemu-aarch64 下逐条试执行指令。
// fork 子进程执行，SIGILL/SEGV/FPE/TRAP → 退出码 70（非法）；
// 正常执行或被 svc 改变流程 → 视为架构合法。
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

static void handler(int s) { (void)s; _exit(70); }

int main(int argc, char **argv) {
    FILE *f = fopen(argv[1], "r");
    char line[128];
    while (fgets(line, sizeof line, f)) {
        uint32_t w = (uint32_t)strtoul(line, NULL, 16);
        void *p = mmap(0, 4096, PROT_READ | PROT_WRITE | PROT_EXEC,
                       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED) { perror("mmap"); return 1; }
        *(uint32_t *)p = w;
        *(uint32_t *)((char *)p + 4) = 0xd65f03c0; /* ret */
        pid_t pid = fork();
        if (pid == 0) {
            signal(SIGILL, handler); signal(SIGSEGV, handler);
            signal(SIGFPE, handler); signal(SIGTRAP, handler);
            alarm(1);
            ((void (*)(void))p)();
            _exit(0);
        }
        int st = 0;
        waitpid(pid, &st, 0);
        int code = WIFEXITED(st) ? WEXITSTATUS(st) : 99;
        printf("%08x %d\n", w, code);
        fflush(stdout);
        munmap(p, 4096);
    }
    return 0;
}
