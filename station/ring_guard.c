// ring_guard.so: preload для platformd (Станция 1, tulip).
// Пока jarvisd владеет кольцом (создаёт /dev/jarvisd/ring-owner.jv), записи
// штатной Алисы в /dev/i2c-0 глушатся: два писателя в одно кольцо дают
// дёргание анимации у jarvisd. Когда флага нет (кольцом рисует Алиса) —
// всё проходит насквозь, стоковое поведение не меняется.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdbool.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

static const char *FLAG = "/dev/jarvisd/ring-owner.jv";
static const char *BUS = "/dev/i2c-0";
static volatile int ring_fd = -1;

static bool jarvis_owns(void) { return access(FLAG, F_OK) == 0; }

static void note_fd(const char *path, int fd) {
    if (fd >= 0 && path && strcmp(path, BUS) == 0) ring_fd = fd;
}

int open(const char *path, int flags, ...) {
    mode_t mode = 0;
    if (flags & (O_CREAT | O_TMPFILE)) {
        va_list ap;
        va_start(ap, flags);
        mode = va_arg(ap, mode_t);
        va_end(ap);
    }
    int (*real)(const char *, int, mode_t) = (void *)dlsym(RTLD_NEXT, "open");
    int fd = real(path, flags, mode);
    note_fd(path, fd);
    return fd;
}

int openat(int dirfd, const char *path, int flags, ...) {
    mode_t mode = 0;
    if (flags & (O_CREAT | O_TMPFILE)) {
        va_list ap;
        va_start(ap, flags);
        mode = va_arg(ap, mode_t);
        va_end(ap);
    }
    int (*real)(int, const char *, int, mode_t) = (void *)dlsym(RTLD_NEXT, "openat");
    int fd = real(dirfd, path, flags, mode);
    note_fd(path, fd);
    return fd;
}

ssize_t write(int fd, const void *buf, size_t n) {
    if (fd >= 0 && fd == ring_fd && jarvis_owns()) return (ssize_t)n;
    ssize_t (*real)(int, const void *, size_t) = (void *)dlsym(RTLD_NEXT, "write");
    return real(fd, buf, n);
}

int ioctl(int fd, int req, ...) {
    va_list ap;
    va_start(ap, req);
    void *arg = va_arg(ap, void *);
    va_end(ap);
    if (fd >= 0 && fd == ring_fd && jarvis_owns()) return 0;
    int (*real)(int, int, void *) = (void *)dlsym(RTLD_NEXT, "ioctl");
    return real(fd, req, arg);
}

int close(int fd) {
    if (fd >= 0 && fd == ring_fd) ring_fd = -1;
    int (*real)(int) = (void *)dlsym(RTLD_NEXT, "close");
    return real(fd);
}
