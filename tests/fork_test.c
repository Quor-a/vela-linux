#include <stdio.h>
#include <unistd.h>
#include <sys/wait.h>
#include <string.h>
int main(void) {
    setvbuf(stdout, 0, 2, 0);
    int pfd[2];
    if (pipe(pfd) != 0) { printf("pipe fail\n"); return 1; }
    printf("before fork\n");
    pid_t pid = fork();
    if (pid == 0) {
        close(pfd[1]);
        char buf[64];
        ssize_t n = read(pfd[0], buf, sizeof(buf) - 1);
        if (n < 0) n = 0;
        buf[n] = 0;
        printf("child got: %s\n", buf);
        printf("child pid=%d ppid=%d\n", getpid(), getppid());
        _exit(42);
    } else {
        close(pfd[0]);
        const char *msg = "hello-from-parent";
        write(pfd[1], msg, strlen(msg));
        close(pfd[1]);
        int st = 0;
        pid_t w = waitpid(pid, &st, 0);
        printf("parent: wait=%d exit=%d\n", (int)w, WEXITSTATUS(st));
        // 第二个 fork：子进程独立内存测试
        pid_t p2 = fork();
        if (p2 == 0) {
            printf("child2 sees data=%d\n", 7);
            _exit(3);
        }
        waitpid(p2, &st, 0);
        printf("parent: child2 exit=%d\n", WEXITSTATUS(st));
    }
    printf("done\n");
    return 0;
}
