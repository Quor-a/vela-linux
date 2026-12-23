#include <stdio.h>
#include <unistd.h>
#include <sys/wait.h>
int main(void) {
    setvbuf(stdout, 0, 2, 0);
    pid_t pid = fork();
    if (pid == 0) {
        char *argv[] = {"/tmp/exec_target", "a", "bb", 0};
        char *envp[] = {"FOO=bar", 0};
        int r = execve("/tmp/exec_target", argv, envp);
        printf("exec failed r=%d\n", r);
        _exit(9);
    }
    int st = 0;
    waitpid(pid, &st, 0);
    printf("parent: exit=%d\n", WEXITSTATUS(st));
    return 0;
}
