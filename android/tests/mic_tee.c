/* Прослойка микрофона с поддельной штатной библиотекой. -DFAKE_VQE собирает саму подделку. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <math.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#include "../audio_effect.h"

#ifdef FAKE_VQE
/* Штатная обработка «чистит» звук: канал 1 на выходе — вход плюс 1. */
static int32_t process(effect_handle_t h, audio_buffer_t *in, audio_buffer_t *out) {
    (void)h;
    if (in->frameCount == 7) return -61;
    for (size_t i = 0; i < in->frameCount * 16; i++) out->s16[i] = (int16_t)(in->s16[i] + (i % 16 == 1));
    return 0;
}
static int32_t command(effect_handle_t h, uint32_t cmd, uint32_t size, void *data, uint32_t *rs, void *r) {
    (void)h; (void)size; (void)data;
    if (cmd == 77) return -77;
    if (rs && *rs == 4 && r) *(int32_t *)r = 5;
    return 0;
}
static int32_t descriptor(effect_handle_t h, effect_descriptor_t *d) { (void)h; strcpy(d->name, "штатный"); return 0; }
static const struct effect_interface_s table = {process, command, descriptor, NULL};
static int32_t create(const effect_uuid_t *u, int32_t s, int32_t io, effect_handle_t *h) {
    (void)io; (void)s;
    if (u->timeLow != 0x37800c12) return -ENOENT;
    const struct effect_interface_s **mine = malloc(sizeof *mine);
    *mine = &table; *h = mine;
    return 0;
}
static int32_t release(effect_handle_t h) { free((void *)h); return 0; }
static int32_t lib_descriptor(const effect_uuid_t *u, effect_descriptor_t *d) { (void)u; strcpy(d->name, "из библиотеки"); return 3; }
#ifndef FAKE_VERSION
#define FAKE_VERSION 0x30000
#endif
audio_effect_library_t AELI = {AUDIO_EFFECT_LIBRARY_TAG, FAKE_VERSION, "YandexVQE", "Yandex", create, release, lib_descriptor};
#else

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x); exit(1); } } while (0)
#define N 3072
static const effect_uuid_t uuid = {.timeLow = 0x37800c12};
static int16_t in[N * 16], out[N * 16];
static long at;

static int bind_dgram(const char *path) {
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    strcpy(a.sun_path, path);
    unlink(a.sun_path);
    CHECK(fd >= 0 && !bind(fd, (void *)&a, sizeof a));
    int big = 1 << 20;
    setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &big, sizeof big);
    return fd;
}

static int mic_socket(void) {
    return bind_dgram(MIC_TEE_SOCKET);
}

#ifndef MIC_TEE_RAW_SOCKET
#define MIC_TEE_RAW_SOCKET "/tmp/jarvisd/raw_mic.sock"
#endif

#ifndef MIC_TEE_NEAR_SOCKET
#define MIC_TEE_NEAR_SOCKET "/tmp/jarvisd/near_mic.sock"
#endif

#ifndef CTL_NAME
#define CTL_NAME "jarvis-mic-tee"
#endif

static int ctl(const char *cmd) {
    int fd = socket(AF_UNIX, SOCK_DGRAM, 0);
    struct sockaddr_un a = {.sun_family = AF_UNIX}, me = {.sun_family = AF_UNIX};
    memcpy(a.sun_path + 1, CTL_NAME, sizeof(CTL_NAME) - 1);
    socklen_t len = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + sizeof(CTL_NAME));
    CHECK(!bind(fd, (void *)&me, sizeof(sa_family_t)));
    CHECK(sendto(fd, cmd, strlen(cmd), 0, (void *)&a, len) == (ssize_t)strlen(cmd));
    return fd;
}

static double loud = 10000;
/* Блок записи: тон hz в канале 1 (vqe_0 без ×30), в остальных каналах постоянные числа. */
static int32_t block(effect_handle_t h, double hz, size_t n) {
    for (size_t i = 0; i < n; i++, at++) {
        int16_t s = (int16_t)(loud * sin(2 * M_PI * hz * (double)at / 48000));
        for (int c = 0; c < 16; c++) in[i * 16 + c] = (c == 1) ? s : (int16_t)(100 + c);
    }
    audio_buffer_t a = {.frameCount = n, .s16 = in}, b = {.frameCount = n, .s16 = out};
    return (*h)->process(h, &a, &b);
}

/* Общая пачка: громкость одной из трёх дорожек. */
static double heard_near(int fd, int lane, int *packets) {
    int16_t f[1000];
    double sq = 0;
    long k = 0;
    ssize_t n;
    *packets = 0;
    while ((n = recv(fd, f, sizeof f, 0)) > 0) {
        CHECK(n == 960);
        if (++*packets > 3) for (int i = lane; i < 480; i += 3, k++) sq += (double)f[i] * f[i];
    }
    return k ? sqrt(sq / (double)k) : 0;
}

static double heard(int fd, int *packets) {
    int16_t f[400];
    double sq = 0;
    long k = 0;
    ssize_t n;
    *packets = 0;
    while ((n = recv(fd, f, sizeof f, 0)) > 0) {
        CHECK(n == 320);
        if (++*packets > 3) for (int i = 0; i < 160; i++, k++) sq += (double)f[i] * f[i];
    }
    return k ? sqrt(sq / (double)k) : 0;
}

static effect_handle_t effect(const audio_effect_library_t *lib) {
    effect_handle_t h = NULL;
    CHECK(!lib->create_effect(&uuid, 9, 62, &h) && h);
    effect_config_t c = {0};
    c.inputCfg = c.outputCfg = (buffer_config_t){.samplingRate = 48000, .channels = 0x8000ffff, .format = 1};
    int32_t r = 0;
    uint32_t size = 4;
    CHECK(!(*h)->command(h, EFFECT_CMD_SET_CONFIG, sizeof c, &c, &size, &r) && r == 5);
    return h;
}

static int original_out(void) {
    for (size_t i = 0; i < N * 16; i++) if (out[i] != (int16_t)(in[i] + (i % 16 == 1))) return 0;
    return 1;
}
static int silent_out(void) {
    for (size_t i = 0; i < N * 16; i++) if (out[i]) return 0;
    return 1;
}

int main(int argc, char **argv) {
    CHECK(argc == 3);
    void *so = dlopen(argv[1], RTLD_NOW);
    if (!so) fprintf(stderr, "%s\n", dlerror());
    CHECK(so);
    const audio_effect_library_t *lib = dlsym(so, "AELI");
    CHECK(lib && lib->tag == AUDIO_EFFECT_LIBRARY_TAG && lib->version == 0x30000);
    effect_handle_t h = NULL;
    effect_descriptor_t d = {0};
    if (!strcmp(argv[2], "broken")) { /* 2.5: штатной библиотеки нет или она чужого вида */
        CHECK(lib->create_effect(&uuid, 1, 1, &h) < 0 && !h && lib->get_descriptor(&uuid, &d) < 0);
        puts("ok broken");
        return 0;
    }
    int n;
    /* 2.3: описание, ошибки и команды штатные */
    CHECK(lib->get_descriptor(&uuid, &d) == 3 && !strcmp(d.name, "из библиотеки"));
    effect_uuid_t other = {.timeLow = 1};
    CHECK(lib->create_effect(&other, 1, 1, &h) == -ENOENT && !h);
    h = effect(lib);
    CHECK((*h)->process_reverse == NULL && !(*h)->get_descriptor(h, &d) && !strcmp(d.name, "штатный"));
    CHECK((*h)->command(h, 77, 0, NULL, NULL, NULL) == -77);

    /* Частичное обновление буфера не сбрасывает частоту, каналы и формат */
    effect_config_t partial = {0};
    partial.outputCfg.mask = EFFECT_CONFIG_BUFFER;
    CHECK(!(*h)->command(h, EFFECT_CMD_SET_CONFIG, sizeof partial, &partial, NULL, NULL));

    /* 2.4: jarvisd ещё не запущен */
    unlink(MIC_TEE_SOCKET);
    unlink(MIC_TEE_RAW_SOCKET);
    unlink(MIC_TEE_NEAR_SOCKET);
    CHECK(!block(h, 1000, N) && original_out());
    int mic = mic_socket();
    int raw = bind_dgram(MIC_TEE_RAW_SOCKET), near = bind_dgram(MIC_TEE_NEAR_SOCKET);

    /* 2.2: 48 → 16 кГц, речь на месте (канал 1) и втрое громче, выше 8 кГц не заворачивается вниз, сырой канал 4 идёт в raw_mic.sock */
    for (int i = 0; i < 10; i++) CHECK(!block(h, 1000, N) && original_out());
    double tone = heard(mic, &n);
    CHECK(n == 64 && fabs(tone - 3 * 7071) < 450);
    int rn = 0;
    double raw_ch4 = heard(raw, &rn);
    CHECK(rn == 64 && fabs(raw_ch4 - 104.0) < 5.0);
    /* 7.16: рядом все три дорожки одной пачкой; третья, канал 13, — что играет сама колонка, без усиления */
    double together[3] = {heard_near(near, 0, &rn), 0, 0};
    CHECK(rn == 64 && fabs(together[0] - 3 * 7071) < 450);
    for (int lane = 1; lane < 3; lane++) {
        for (int i = 0; i < 10; i++) CHECK(!block(h, 1000, N));
        together[lane] = heard_near(near, lane, &rn);
        CHECK(rn == 64 && fabs(together[lane] - (lane == 1 ? 104.0 : 113.0)) < 5.0);
    }
    heard(mic, &n);
    for (int i = 0; i < 10; i++) CHECK(!block(h, 11000, N));
    double alias = heard(mic, &n);
    CHECK(n == 64 && alias < 120);
    printf("1 кГц %.0f, 11 кГц %.1f, raw4 %.1f\n", tone, alias, raw_ch4);

    /* Крик в упор упирается в предел, а не переворачивается */
    loud = 30000;
    for (int i = 0; i < 10; i++) CHECK(!block(h, 1000, N) && original_out());
    double shout = heard(mic, &n);
    CHECK(n == 64 && shout > 28000 && shout < 32768);
    loud = 10000;
    for (int i = 0; i < 2; i++) CHECK(!block(h, 1000, N));
    heard(mic, &n);

    /* Ошибка штатной обработки уходит наверх, кадров нет */
    CHECK(block(h, 1000, 7) == -61);
    heard(mic, &n);
    CHECK(n == 0);

    /* 2.6: тишина Алисе только на время аренды, копия Джарвису идёт */
    close(ctl("QUIET 60"));
    CHECK(!block(h, 1000, N) && silent_out());
    heard(mic, &n);
    CHECK(n >= 6);
    usleep(80000);
    CHECK(!block(h, 1000, N) && original_out());
    close(ctl("QUIET 999999"));
    CHECK(!block(h, 1000, N) && silent_out());
    usleep(2700000);
    CHECK(!block(h, 1000, N) && silent_out());
    usleep(400000);
    CHECK(!block(h, 1000, N) && original_out());
    close(ctl("QUIET 2000"));
    CHECK(!block(h, 1000, N) && silent_out());
    close(ctl("QUIET 0"));
    CHECK(!block(h, 1000, N) && original_out());
    heard(mic, &n);

    /* 2.8: запись пересоздали. Шлёт только новая, а после её закрытия снова старая */
    effect_handle_t second = effect(lib);
    CHECK(!block(h, 1000, N));
    heard(mic, &n);
    CHECK(n == 0);
    CHECK(!block(second, 1000, N));
    heard(mic, &n);
    CHECK(n == 6);
    CHECK(!lib->release_effect(second) && !block(h, 1000, N));
    heard(mic, &n);
    CHECK(n >= 6);

    int fd = ctl("STATUS");
    CHECK(!block(h, 1000, N));
    char reply[512] = {0};
    CHECK(recv(fd, reply, sizeof reply - 1, 0) > 0 && strstr(reply, "\"dropped\":6,") && strstr(reply, "\"quiet\":false")
          && strstr(reply, "\"rate\":48000") && strstr(reply, "\"lanes\":16") && strstr(reply, "\"lane\":1")
          && strstr(reply, "\"raw_lane\":4") && strstr(reply, "\"own_lane\":13"));
    fputs(reply, stdout);
    close(fd);

    /* CHANS возвращает RMS по всем каналам, LANE переключает канал, RAWLANE -1 выключает сырой поток */
    fd = ctl("CHANS");
    CHECK(!block(h, 1000, N));
    memset(reply, 0, sizeof reply);
    CHECK(recv(fd, reply, sizeof reply - 1, 0) > 0 && strstr(reply, "\"out_rms\":[") && strstr(reply, "\"in_rms\":["));
    fputs(reply, stdout);
    close(fd);
    heard(mic, &n);
    close(ctl("LANE 5"));
    for (int i = 0; i < 6; i++) CHECK(!block(h, 1000, N));
    double ch5 = heard(mic, &n);
    if (!(n >= 30 && fabs(ch5 - 315.0) < 15.0)) fprintf(stderr, "n=%d ch5=%.1f\n", n, ch5);
    CHECK(n >= 30 && fabs(ch5 - 315.0) < 15.0);
    close(ctl("LANE 1"));
    heard(raw, &rn);
    close(ctl("RAWLANE -1"));
    for (int i = 0; i < 2; i++) CHECK(!block(h, 1000, N));
    heard(raw, &rn);
    for (int i = 0; i < 4; i++) CHECK(!block(h, 1000, N));
    heard(raw, &rn);
    CHECK(rn == 0);
    close(ctl("RAWLANE 4"));
    heard_near(near, 2, &rn);
    CHECK(rn > 0);
    close(ctl("OWNLANE 12"));
    for (int i = 0; i < 10; i++) CHECK(!block(h, 1000, N));
    double own12 = heard_near(near, 2, &rn);
    CHECK(rn == 64 && fabs(own12 - 112.0) < 5.0);

    /* 2.4: jarvisd завис и не читает. Вызов не ждёт */
    for (int i = 0; i < 400; i++) CHECK(!block(h, 1000, N) && original_out());

    close(raw);
    close(near);
    CHECK(!lib->release_effect(h) && lib->release_effect(NULL) == -EINVAL);
    unlink(MIC_TEE_SOCKET);
    unlink(MIC_TEE_RAW_SOCKET);
    unlink(MIC_TEE_NEAR_SOCKET);
    puts("ok");
    return 0;
}
#endif
