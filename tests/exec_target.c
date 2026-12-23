#include <stdio.h>
#include <stdlib.h>
int main(int argc, char **argv, char **envp) {
    setvbuf(stdout, 0, 2, 0);
    printf("target: argc=%d argv1=%s\n", argc, argc > 1 ? argv[1] : "-");
    for (int i = 0; envp[i]; i++) printf("env: %s\n", envp[i]);
    printf("target: pid=%d\n", getpid());
    return 77;
}
