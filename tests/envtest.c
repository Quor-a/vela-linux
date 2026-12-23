#include <stdio.h>
#include <stdlib.h>
int main(){ printf("LD_DEBUG=%s\n", getenv("LD_DEBUG") ? getenv("LD_DEBUG") : "(null)"); printf("FOO=%s\n", getenv("FOO")?getenv("FOO"):"(null)"); return 0; }
