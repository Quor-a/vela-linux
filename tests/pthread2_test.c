#include <stdio.h>
#include <pthread.h>
#include <unistd.h>
#include <sys/syscall.h>
static int shared = 0;
static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static int ready = 0;
static void *writer(void *arg) {
    (void)arg;
    usleep(10000);
    shared = 12345;
    pthread_mutex_lock(&mu);
    ready = 1;
    pthread_cond_signal(&cv);
    pthread_mutex_unlock(&mu);
    return NULL;
}
static void *reader(void *arg) {
    (void)arg;
    pthread_mutex_lock(&mu);
    while (!ready) pthread_cond_wait(&cv, &mu);
    pthread_mutex_unlock(&mu);
    printf("reader sees shared=%d tid=%ld\n", shared, syscall(SYS_gettid));
    return NULL;
}
int main(void) {
    setvbuf(stdout, 0, 2, 0);
    pthread_t a, b;
    pthread_create(&a, NULL, writer, NULL);
    pthread_create(&b, NULL, reader, NULL);
    pthread_join(a, NULL);
    pthread_join(b, NULL);
    printf("main tid=%ld shared=%d\n", syscall(SYS_gettid), shared);
    return 0;
}
