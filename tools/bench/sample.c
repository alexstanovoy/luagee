/* A small parent for wait4. Forking a benchmark directly from Python can
 * include the controller's pre-exec memory in the child's RSS high-water mark. */
#define _DEFAULT_SOURCE
#define _DARWIN_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc < 3) {
        return 2;
    }
    char *endptr = NULL;
    errno = 0;
    long fd = strtol(argv[1], &endptr, 10);
    if (errno != 0 || endptr == argv[1] || *endptr != '\0' || fd < 0 || fd > INT_MAX) {
        fprintf(stderr, "invalid sample descriptor: %s\n", argv[1]);
        return 2;
    }
    int output = (int)fd;
    if (fcntl(output, F_SETFD, FD_CLOEXEC) < 0) {
        perror("set sample descriptor");
        return 1;
    }
    struct timespec start, end;
    if (clock_gettime(CLOCK_MONOTONIC, &start) < 0) {
        perror("start sample clock");
        return 1;
    }
    pid_t child = fork();
    if (child < 0) {
        perror("fork benchmark");
        return 1;
    }
    if (child == 0) {
        execvp(argv[2], &argv[2]);
        perror(argv[2]);
        _exit(127);
    }
    struct rusage usage;
    int status;
    pid_t reaped;
    do {
        reaped = wait4(child, &status, 0, &usage);
    } while (reaped < 0 && errno == EINTR);
    if (reaped < 0 || clock_gettime(CLOCK_MONOTONIC, &end) < 0) {
        perror("finish sample");
        return 1;
    }
    int64_t nanos = (int64_t)(end.tv_sec - start.tv_sec) * INT64_C(1000000000)
        + (end.tv_nsec - start.tv_nsec);
    if (dprintf(output, "%" PRId64 " %ld\n", nanos, usage.ru_maxrss) < 0) {
        perror("write sample");
        return 1;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}
