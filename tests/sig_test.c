#include <stdio.h>
#include <signal.h>
#include <unistd.h>
#include <sys/syscall.h>
static volatile int count = 0;
static void h(int s) { count += s; }
int main(void) {
    struct sigaction sa = {0};
    sa.sa_handler = h;
    sigaction(SIGUSR1, &sa, 0);
    syscall(SYS_tgkill, getpid(), syscall(SYS_gettid), SIGUSR1);
    syscall(SYS_tgkill, getpid(), syscall(SYS_gettid), SIGUSR1);
    printf("count=%d\\n", count);
    return count == 2 * SIGUSR1 ? 0 : 1;
}
