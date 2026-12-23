#include <stdio.h>
#include <pthread.h>
#include <unistd.h>
#define N 4
static int counter = 0;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static void *worker(void *arg) {
    long id = (long)arg;
    for (int i = 0; i < 100; i++) {
        pthread_mutex_lock(&mu);
        counter++;
        pthread_mutex_unlock(&mu);
    }
    printf("thread %ld done\n", id);
    return NULL;
}
int main(void) {
    setvbuf(stdout, 0, 2, 0);
    pthread_t th[N];
    for (long i = 0; i < N; i++) pthread_create(&th[i], NULL, worker, (void*)i);
    for (int i = 0; i < N; i++) pthread_join(th[i], NULL);
    printf("counter=%d\n", counter);
    return 0;
}
