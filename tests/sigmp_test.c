#include <stdio.h>
#include <signal.h>
#include <unistd.h>
#include <sys/wait.h>
static volatile int got_chld = 0;
static volatile int got_usr1 = 0;
static void chld_handler(int s) { (void)s; got_chld++; }
static void usr1_handler(int s) { (void)s; got_usr1 = 1; }
int main(void) {
    setvbuf(stdout, 0, 2, 0);
    signal(SIGCHLD, chld_handler);
    signal(SIGUSR1, usr1_handler);
    pid_t c1 = fork();
    if (c1 == 0) _exit(10);
    pid_t c2 = fork();
    if (c2 == 0) {
        // 等 SIGUSR1
        while (!got_usr1) { usleep(1000); }
        printf("child got SIGUSR1\n");
        _exit(20);
    }
    // 给 c2 发跨进程信号
    kill(c2, SIGUSR1);
    int st = 0;
    waitpid(c1, &st, 0);
    waitpid(c2, &st, 0);
    printf("c1 exit=%d c2 exit=%d\n", 10, WEXITSTATUS(st));
    printf("sigchld count=%d\n", got_chld);
    return 0;
}
