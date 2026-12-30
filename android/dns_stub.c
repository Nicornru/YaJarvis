/*
 * Minimal RAM-only local DNS forwarder (127.0.0.1:53 -> upstream IPv4:53)
 * for musl static binaries on Android when /etc/resolv.conf is absent.
 *
 * Usage: dns-stub <upstream_ipv4> [fallback_ipv4]
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define MAX_SLOTS 64
#define TIMEOUT_MS 3000
#define DNS_MAX_UDP 4096

typedef struct {
    int fd;
    struct sockaddr_in client;
    socklen_t client_len;
    int64_t deadline_ms;
    uint16_t id;
    int tried_fallback;
    uint8_t query[DNS_MAX_UDP];
    size_t query_len;
} slot_t;

typedef struct {
    int cfd;
    struct sockaddr_in up[2];
    int up_count;
} tcp_arg_t;

static volatile sig_atomic_t g_stop = 0;
static slot_t g_slots[MAX_SLOTS];

static void on_sig(int s) { (void)s; g_stop = 1; }

static int64_t now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static void close_slot(int i) {
    if (g_slots[i].fd >= 0) {
        close(g_slots[i].fd);
        g_slots[i].fd = -1;
    }
}

static ssize_t read_exact(int fd, uint8_t *buf, size_t n) {
    size_t off = 0;
    while (off < n) {
        ssize_t r = recv(fd, buf + off, n - off, 0);
        if (r > 0) off += (size_t)r;
        else if (r == 0) return 0;
        else if (errno != EINTR) return -1;
    }
    return (ssize_t)off;
}

static int write_exact(int fd, const uint8_t *buf, size_t n) {
    size_t off = 0;
    while (off < n) {
        ssize_t w = send(fd, buf + off, n - off, MSG_NOSIGNAL);
        if (w > 0) off += (size_t)w;
        else if (w < 0 && errno == EINTR) continue;
        else return -1;
    }
    return 0;
}

static void *tcp_worker(void *p) {
    tcp_arg_t *arg = (tcp_arg_t *)p;
    int cfd = arg->cfd;
    struct sockaddr_in ups[2] = { arg->up[0], arg->up[1] };
    int up_count = arg->up_count;
    free(arg);

    struct timeval tv = { .tv_sec = 4, .tv_usec = 0 };
    setsockopt(cfd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    setsockopt(cfd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);

    uint8_t lenbuf[2];
    if (read_exact(cfd, lenbuf, 2) != 2) { close(cfd); return NULL; }
    size_t qlen = ((size_t)lenbuf[0] << 8) | lenbuf[1];
    if (qlen == 0 || qlen > 65535) { close(cfd); return NULL; }
    uint8_t *buf = malloc(qlen + 2);
    if (!buf) { close(cfd); return NULL; }
    buf[0] = lenbuf[0];
    buf[1] = lenbuf[1];
    if (read_exact(cfd, buf + 2, qlen) != (ssize_t)qlen) {
        free(buf); close(cfd); return NULL;
    }

    for (int u = 0; u < up_count; u++) {
        int ufd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
        if (ufd < 0) continue;
        setsockopt(ufd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
        setsockopt(ufd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
        if (connect(ufd, (struct sockaddr *)&ups[u], sizeof ups[u]) == 0 &&
            write_exact(ufd, buf, qlen + 2) == 0 &&
            read_exact(ufd, lenbuf, 2) == 2) {
            size_t rlen = ((size_t)lenbuf[0] << 8) | lenbuf[1];
            uint8_t *rbuf = rlen > 0 ? malloc(rlen + 2) : NULL;
            if (rbuf) {
                rbuf[0] = lenbuf[0];
                rbuf[1] = lenbuf[1];
                if (read_exact(ufd, rbuf + 2, rlen) == (ssize_t)rlen) {
                    write_exact(cfd, rbuf, rlen + 2);
                    free(rbuf);
                    close(ufd);
                    break;
                }
                free(rbuf);
            }
        }
        close(ufd);
    }

    free(buf);
    close(cfd);
    return NULL;
}

int main(int argc, char **argv) {
    if (argc < 2 || argc > 3) {
        fprintf(stderr, "usage: %s <upstream_ipv4> [fallback_ipv4]\n", argv[0]);
        return 2;
    }

    struct sockaddr_in ups[2];
    memset(ups, 0, sizeof ups);
    ups[0].sin_family = AF_INET;
    ups[0].sin_port = htons(53);
    if (inet_pton(AF_INET, argv[1], &ups[0].sin_addr) != 1) {
        fprintf(stderr, "dns-stub: invalid upstream IPv4: %s\n", argv[1]);
        return 2;
    }
    const char *fb = argc == 3 ? argv[2] : "1.1.1.1";
    int up_count = 1;
    ups[1].sin_family = AF_INET;
    ups[1].sin_port = htons(53);
    if (inet_pton(AF_INET, fb, &ups[1].sin_addr) == 1 &&
        ups[1].sin_addr.s_addr != ups[0].sin_addr.s_addr) {
        up_count = 2;
    }

    signal(SIGINT, on_sig);
    signal(SIGTERM, on_sig);
    signal(SIGPIPE, SIG_IGN);

    for (int i = 0; i < MAX_SLOTS; i++) g_slots[i].fd = -1;

    struct sockaddr_in bind_addr;
    memset(&bind_addr, 0, sizeof bind_addr);
    bind_addr.sin_family = AF_INET;
    bind_addr.sin_port = htons(53);
    bind_addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);

    int udp_fd = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    int tcp_fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    int one = 1;
    if (udp_fd < 0 || tcp_fd < 0) {
        perror("socket");
        return 1;
    }
    setsockopt(udp_fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(tcp_fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    if (bind(udp_fd, (struct sockaddr *)&bind_addr, sizeof bind_addr) < 0) {
        perror("bind udp 127.0.0.1:53");
        return 1;
    }
    if (bind(tcp_fd, (struct sockaddr *)&bind_addr, sizeof bind_addr) < 0 || listen(tcp_fd, 16) < 0) {
        perror("bind/listen tcp 127.0.0.1:53");
        return 1;
    }

    fprintf(stderr, "dns-stub: listening 127.0.0.1:53 -> %s%s%s\n",
            argv[1], up_count > 1 ? " / " : "", up_count > 1 ? fb : "");
    fflush(stderr);

    uint8_t pkt[DNS_MAX_UDP];
    struct pollfd pfds[2 + MAX_SLOTS];
    int slot_idx[MAX_SLOTS];

    while (!g_stop) {
        int64_t now = now_ms();
        int nfds = 0;
        pfds[nfds++] = (struct pollfd){ .fd = udp_fd, .events = POLLIN, .revents = 0 };
        pfds[nfds++] = (struct pollfd){ .fd = tcp_fd, .events = POLLIN, .revents = 0 };

        int ns = 0;
        for (int i = 0; i < MAX_SLOTS; i++) {
            if (g_slots[i].fd < 0) continue;
            if (now >= g_slots[i].deadline_ms) {
                if (up_count > 1 && !g_slots[i].tried_fallback) {
                    g_slots[i].tried_fallback = 1;
                    g_slots[i].deadline_ms = now + TIMEOUT_MS;
                    (void)sendto(g_slots[i].fd, g_slots[i].query, g_slots[i].query_len,
                                 MSG_DONTWAIT, (struct sockaddr *)&ups[1], sizeof ups[1]);
                } else {
                    close_slot(i);
                    continue;
                }
            }
            slot_idx[ns++] = i;
            pfds[nfds++] = (struct pollfd){ .fd = g_slots[i].fd, .events = POLLIN, .revents = 0 };
        }

        int rc = poll(pfds, (nfds_t)nfds, 250);
        if (rc < 0) {
            if (errno == EINTR) continue;
            break;
        }
        now = now_ms();

        if (pfds[0].revents & POLLIN) {
            for (;;) {
                struct sockaddr_in cli;
                socklen_t clen = sizeof cli;
                ssize_t n = recvfrom(udp_fd, pkt, sizeof pkt, MSG_DONTWAIT, (struct sockaddr *)&cli, &clen);
                if (n <= 0) break;
                if (n < 12) continue;

                int chosen = -1, oldest = 0;
                for (int i = 0; i < MAX_SLOTS; i++) {
                    if (g_slots[i].fd < 0) { chosen = i; break; }
                    if (g_slots[i].deadline_ms < g_slots[oldest].deadline_ms) oldest = i;
                }
                if (chosen < 0) { close_slot(oldest); chosen = oldest; }

                int ufd = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
                if (ufd < 0) continue;
                g_slots[chosen].fd = ufd;
                g_slots[chosen].client = cli;
                g_slots[chosen].client_len = clen;
                g_slots[chosen].deadline_ms = now + (up_count > 1 ? 1500 : TIMEOUT_MS);
                g_slots[chosen].id = (uint16_t)(((uint16_t)pkt[0] << 8) | pkt[1]);
                g_slots[chosen].tried_fallback = 0;
                memcpy(g_slots[chosen].query, pkt, (size_t)n);
                g_slots[chosen].query_len = (size_t)n;
                if (sendto(ufd, pkt, (size_t)n, MSG_DONTWAIT,
                           (struct sockaddr *)&ups[0], sizeof ups[0]) < 0) {
                    close_slot(chosen);
                }
            }
        }

        if (pfds[1].revents & POLLIN) {
            for (;;) {
                int cfd = accept4(tcp_fd, NULL, NULL, SOCK_CLOEXEC);
                if (cfd < 0) break;
                tcp_arg_t *arg = malloc(sizeof *arg);
                if (!arg) { close(cfd); continue; }
                arg->cfd = cfd;
                arg->up[0] = ups[0];
                arg->up[1] = ups[1];
                arg->up_count = up_count;
                pthread_t th;
                pthread_attr_t attr;
                pthread_attr_init(&attr);
                pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
                pthread_attr_setstacksize(&attr, 128 * 1024);
                if (pthread_create(&th, &attr, tcp_worker, arg) != 0) {
                    free(arg);
                    close(cfd);
                }
                pthread_attr_destroy(&attr);
            }
        }

        for (int k = 0; k < ns; k++) {
            if (!(pfds[2 + k].revents & POLLIN)) continue;
            int i = slot_idx[k];
            ssize_t n = recv(g_slots[i].fd, pkt, sizeof pkt, MSG_DONTWAIT);
            if (n >= 2) {
                uint16_t rid = (uint16_t)(((uint16_t)pkt[0] << 8) | pkt[1]);
                if (rid == g_slots[i].id) {
                    (void)sendto(udp_fd, pkt, (size_t)n, MSG_DONTWAIT,
                                 (struct sockaddr *)&g_slots[i].client, g_slots[i].client_len);
                    close_slot(i);
                }
            }
        }
    }

    for (int i = 0; i < MAX_SLOTS; i++) close_slot(i);
    close(udp_fd);
    close(tcp_fd);
    return 0;
}
