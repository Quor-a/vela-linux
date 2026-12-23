#include <stdio.h>
int main(){ volatile int *p = (int*)0; printf("before\n"); fflush(stdout); int v = *p; printf("read %d\n", v); return 0; }
