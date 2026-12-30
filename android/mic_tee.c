/*
 * libyandexvqe.so для Станции Макс — копия очищенного микрофона для jarvisd.
 *
 * Android 9 отдаёт микрофон одному приложению, и это Алиса. Поэтому копию берём раньше неё: звуковая
 * служба пропускает запись через эффект YandexVQE, а эта библиотека встаёт на его место и передаёт все
 * вызовы штатной (libyandexvqe.orig.so рядом). Алиса получает тот же звук, jarvisd — канал vqe_0,
 * 16 кГц моно s16le кадрами по 10 мс с громкостью, как от vqe_tap на других Станциях.
 *
 * Правила: ответ и буфер штатной библиотеки не меняются; в process нет ожиданий и выделения памяти;
 * если jarvisd не запущен или не успевает, кадр теряется.
 *
 * Управление: датаграмма в абстрактный сокет @jarvis-mic-tee от root или shell.
 *   QUIET <мс>   — столько отдавать Алисе тишину, не дольше 3000. 0 — вернуть звук сразу.
 *   LANE <n>     — выбрать канал выхода YandexVQE (0..15) для отправки в jarvisd.
 *   RAWLANE <n>  — выбрать сырой канал входа (0..15) для raw_mic.sock, -1 — выключить.
 *   OWNLANE <n>  — канал входа, где лежит то, что сейчас играет сама колонка.
 *   STATUS       — счётчики одной строкой на адрес отправителя.
 *   CHANS        — RMS всех каналов входа и выхода YandexVQE одной JSON-строкой.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#include "audio_effect.h"

#ifndef MIC_TEE_SOCKET
#define MIC_TEE_SOCKET "/tmp/jarvisd/mic.sock"
#endif
#ifndef MIC_TEE_RAW_SOCKET
#define MIC_TEE_RAW_SOCKET "/tmp/jarvisd/raw_mic.sock"
#endif
/* Три дорожки одной пачкой, отсчёт к отсчёту: очищенная, сырая, свой звук. По ним Джарвис решает, чей это голос. */
#ifndef MIC_TEE_NEAR_SOCKET
#define MIC_TEE_NEAR_SOCKET "/tmp/jarvisd/near_mic.sock"
#endif
#ifndef CTL_NAME
#define CTL_NAME "jarvis-mic-tee"
#endif
#define QUIET_MAX_MS 3000
#define FRAME 160
#define TAPS 48
#define MAX_LANES 16
#ifndef MIC_TEE_DEFAULT_LANE
#define MIC_TEE_DEFAULT_LANE 1
#endif
/* Чистый канал Макса втрое тише, чем у Миди и Лайт (замер 29.12.2026), а все пороги речи Джарвиса
 * подобраны под них. Усиливаем до округления, чтобы не терять тихие слова. */
#ifndef MIC_TEE_GAIN
#define MIC_TEE_GAIN 3.0f
#endif
#ifndef MIC_TEE_DEFAULT_RAW_LANE
#define MIC_TEE_DEFAULT_RAW_LANE 4
#endif
/* Каналы 12–14 входа: точная копия того, что играет в динамиках, в тишине ровно нули (замер 29.12.2026). */
#ifndef MIC_TEE_DEFAULT_OWN_LANE
#define MIC_TEE_DEFAULT_OWN_LANE 13
#endif

enum { CLEAN, RAW, OWN, COPIES };

typedef struct {
    const struct effect_interface_s *itfe; /* первым: на него смотрит effect_handle_t */
    struct effect_interface_s table;
    effect_handle_t real;
    uint32_t rate, lanes;
    uint8_t format;
    float ring[COPIES][TAPS];
    unsigned at, phase, filled;
    int16_t frame[COPIES][FRAME];
    uint64_t out_sq[MAX_LANES];
    uint64_t in_sq[MAX_LANES];
    uint32_t stat_n;
} tee_t;

static pthread_once_t once = PTHREAD_ONCE_INIT;
static const audio_effect_library_t *real_lib;
static float fir[TAPS];
/* У каждой дорожки свой сокет: непрочитанное копится на стороне отправителя и на общем задержало бы речь. */
typedef struct {
    int fd;
    struct sockaddr_un addr;
} sink_t;
static sink_t to_mic = {.fd = -1}, to_raw = {.fd = -1}, to_near = {.fd = -1};
static int ctl_fd = -1;
static tee_t *_Atomic speaking;
static _Atomic int64_t quiet_until;
static _Atomic uint32_t tap_lane = MIC_TEE_DEFAULT_LANE;
static _Atomic int32_t raw_lane = MIC_TEE_DEFAULT_RAW_LANE, own_lane = MIC_TEE_DEFAULT_OWN_LANE;
static _Atomic uint32_t frames, sent, dropped, peak;
static _Atomic uint32_t calls, last_rate, last_lanes;
static _Atomic uint32_t out_lane_rms[MAX_LANES], in_lane_rms[MAX_LANES];

static int64_t now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void open_sink(sink_t *k, const char *path) {
    k->addr.sun_family = AF_UNIX;
    strcpy(k->addr.sun_path, path);
    k->fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
}

static void open_sockets(void) {
    open_sink(&to_mic, MIC_TEE_SOCKET);
    open_sink(&to_raw, MIC_TEE_RAW_SOCKET);
    open_sink(&to_near, MIC_TEE_NEAR_SOCKET);

    struct sockaddr_un a = {.sun_family = AF_UNIX};
    memcpy(a.sun_path + 1, CTL_NAME, sizeof(CTL_NAME) - 1);
    ctl_fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    int on = 1;
    if (ctl_fd >= 0 && (setsockopt(ctl_fd, SOL_SOCKET, SO_PASSCRED, &on, sizeof on)
        || bind(ctl_fd, (struct sockaddr *)&a, (socklen_t)(offsetof(struct sockaddr_un, sun_path) + sizeof(CTL_NAME))))) {
        close(ctl_fd);
        ctl_fd = -1;
    }
}

/* Штатная библиотека лежит в той же папке. Не нашлась или другого вида — эффекта для системы просто нет. */
static void load_real(void) {
    /* 48 → 16 кГц: срез 7,2 кГц, окно Блэкмана. */
    float sum = 0;
    for (int i = 0; i < TAPS; i++) {
        double x = i - (TAPS - 1) / 2.0, w = 2 * M_PI * i / (TAPS - 1);
        fir[i] = (float)(sin(2 * M_PI * 7200 / 48000 * x) / (M_PI * x) * (0.42 - 0.5 * cos(w) + 0.08 * cos(2 * w)));
        sum += fir[i];
    }
    for (int i = 0; i < TAPS; i++) fir[i] /= sum;
    open_sockets();

    Dl_info me;
    char path[512];
    if (!dladdr((void *)load_real, &me) || !me.dli_fname) return;
    const char *slash = strrchr(me.dli_fname, '/');
    int dir = slash ? (int)(slash - me.dli_fname) + 1 : 0;
    if (snprintf(path, sizeof path, "%.*slibyandexvqe.orig.so", dir, me.dli_fname) >= (int)sizeof path) return;
    void *lib = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    const audio_effect_library_t *d = lib ? dlsym(lib, "AELI") : NULL;
    if (d && d->tag == AUDIO_EFFECT_LIBRARY_TAG && d->version >> 16 == EFFECT_LIBRARY_VERSION >> 16
        && d->create_effect && d->release_effect && d->get_descriptor)
        real_lib = d;
}

static void poll_ctl(void) {
    if (ctl_fd < 0) return;
    for (int iter = 0; iter < 8; iter++) {
    char cmd[64], cred[CMSG_SPACE(sizeof(struct ucred))];
    struct sockaddr_un from;
    struct iovec v = {cmd, sizeof cmd - 1};
    struct msghdr m = {.msg_name = &from, .msg_namelen = sizeof from, .msg_iov = &v, .msg_iovlen = 1,
                       .msg_control = cred, .msg_controllen = sizeof cred};
    ssize_t n = recvmsg(ctl_fd, &m, MSG_DONTWAIT);
    if (n <= 0) return;
    while (n > 0 && (cmd[n - 1] == '\n' || cmd[n - 1] == '\r')) n--;
    cmd[n] = 0;
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    if (!c || c->cmsg_type != SCM_CREDENTIALS) continue;
    struct ucred who;
    memcpy(&who, CMSG_DATA(c), sizeof who);
    if (who.uid != 0 && who.uid != 2000 && who.uid != getuid()) continue;
    if (!strncmp(cmd, "QUIET ", 6)) {
        long ms = strtol(cmd + 6, NULL, 10);
        atomic_store(&quiet_until, ms <= 0 ? 0 : now_ms() + (ms < QUIET_MAX_MS ? ms : QUIET_MAX_MS));
    } else if (!strncmp(cmd, "LANE ", 5)) {
        char *end = NULL;
        long lane = strtol(cmd + 5, &end, 10);
        if (end != cmd + 5 && lane >= 0 && lane < MAX_LANES)
            atomic_store_explicit(&tap_lane, (uint32_t)lane, memory_order_relaxed);
    } else if (!strncmp(cmd, "RAWLANE ", 8) || !strncmp(cmd, "OWNLANE ", 8)) {
        char *end = NULL;
        long lane = strtol(cmd + 8, &end, 10);
        if (end != cmd + 8 && lane >= -1 && lane < MAX_LANES)
            atomic_store_explicit(cmd[0] == 'R' ? &raw_lane : &own_lane, (int32_t)lane, memory_order_relaxed);
    } else if (!strcmp(cmd, "STATUS") && (size_t)m.msg_namelen > offsetof(struct sockaddr_un, sun_path)) {
        char out[320];
        int len = snprintf(out, sizeof out,
                           "{\"frames\":%u,\"sent\":%u,\"dropped\":%u,\"peak\":%u,\"quiet\":%s,\"rate\":%u,\"lanes\":%u,\"lane\":%u,\"raw_lane\":%d,\"own_lane\":%d,\"calls\":%u}\n",
                           atomic_load(&frames), atomic_load(&sent), atomic_load(&dropped), atomic_exchange(&peak, 0),
                           atomic_load(&quiet_until) > now_ms() ? "true" : "false",
                           atomic_load(&last_rate), atomic_load(&last_lanes),
                           atomic_load_explicit(&tap_lane, memory_order_relaxed),
                           atomic_load_explicit(&raw_lane, memory_order_relaxed),
                           atomic_load_explicit(&own_lane, memory_order_relaxed), atomic_load(&calls));
        (void)!sendto(ctl_fd, out, (size_t)len, MSG_DONTWAIT | MSG_NOSIGNAL, (struct sockaddr *)&from, m.msg_namelen);
    } else if (!strcmp(cmd, "CHANS") && (size_t)m.msg_namelen > offsetof(struct sockaddr_un, sun_path)) {
        char out[512];
        int len = snprintf(out, sizeof out, "{\"lanes\":%u,\"lane\":%u,\"out_rms\":[",
                           atomic_load(&last_lanes), atomic_load_explicit(&tap_lane, memory_order_relaxed));
        for (int i = 0; i < MAX_LANES && len > 0 && len < (int)sizeof out - 16; i++)
            len += snprintf(out + len, sizeof out - (size_t)len, "%s%u", i ? "," : "",
                            atomic_load_explicit(&out_lane_rms[i], memory_order_relaxed));
        len += snprintf(out + len, sizeof out - (size_t)len, "],\"in_rms\":[");
        for (int i = 0; i < MAX_LANES && len > 0 && len < (int)sizeof out - 16; i++)
            len += snprintf(out + len, sizeof out - (size_t)len, "%s%u", i ? "," : "",
                            atomic_load_explicit(&in_lane_rms[i], memory_order_relaxed));
        len += snprintf(out + len, sizeof out - (size_t)len, "]}\n");
        if (len > 0 && len < (int)sizeof out)
            (void)!sendto(ctl_fd, out, (size_t)len, MSG_DONTWAIT | MSG_NOSIGNAL, (struct sockaddr *)&from, m.msg_namelen);
    }
    }
}

static void record_rms(tee_t *t, const int16_t *in_pcm, const int16_t *out_pcm, size_t count) {
    uint32_t lanes = t->lanes < MAX_LANES ? t->lanes : MAX_LANES;
    int same = (in_pcm == NULL || in_pcm == out_pcm);
    for (size_t i = 0; i < count; i += 4) {
        const int16_t *op = out_pcm + i * t->lanes;
        const int16_t *ip = same ? op : in_pcm + i * t->lanes;
        for (uint32_t c = 0; c < lanes; c++) {
            int32_t ov = op[c];
            t->out_sq[c] += (uint64_t)(ov * ov);
            if (!same) {
                int32_t iv = ip[c];
                t->in_sq[c] += (uint64_t)(iv * iv);
            }
        }
        t->stat_n++;
    }
    uint32_t window = t->rate >= 16000 ? t->rate / 16 : 1000;
    if (t->stat_n < window) return;
    double n = (double)t->stat_n;
    for (uint32_t c = 0; c < lanes; c++) {
        uint32_t orms = (uint32_t)lrint(sqrt((double)t->out_sq[c] / n));
        uint32_t irms = same ? orms : (uint32_t)lrint(sqrt((double)t->in_sq[c] / n));
        atomic_store_explicit(&out_lane_rms[c], orms, memory_order_relaxed);
        atomic_store_explicit(&in_lane_rms[c], irms, memory_order_relaxed);
        t->out_sq[c] = 0;
        t->in_sq[c] = 0;
    }
    t->stat_n = 0;
}

static int send_to(const sink_t *to, const void *pcm, size_t size) {
    return to->fd >= 0 && sendto(to->fd, pcm, size, MSG_DONTWAIT | MSG_NOSIGNAL,
                                 (const struct sockaddr *)&to->addr, sizeof to->addr) == (ssize_t)size;
}

/* Готовы очередные 10 мс. Общая пачка уходит первой: когда Джарвис прочтёт речь, она уже на месте. */
static void send_frame(const tee_t *t, int inputs) {
    if (inputs) {
        int16_t near[FRAME * COPIES];
        for (int i = 0; i < FRAME; i++)
            for (int c = 0; c < COPIES; c++) near[i * COPIES + c] = t->frame[c][i];
        send_to(&to_near, near, sizeof near);
        send_to(&to_raw, t->frame[RAW], sizeof t->frame[RAW]);
    }
    atomic_fetch_add(&frames, 1);
    atomic_fetch_add(send_to(&to_mic, t->frame[CLEAN], sizeof t->frame[CLEAN]) ? &sent : &dropped, 1);
}

static void copy_lanes(tee_t *t, const int16_t *in, const int16_t *out, size_t count) {
    uint32_t clean = atomic_load_explicit(&tap_lane, memory_order_relaxed);
    int32_t raw = atomic_load_explicit(&raw_lane, memory_order_relaxed), own = atomic_load_explicit(&own_lane, memory_order_relaxed);
    if (clean >= t->lanes) clean = 0;
    int inputs = in && raw >= 0 && own >= 0 && (uint32_t)raw < t->lanes && (uint32_t)own < t->lanes;
    uint32_t top = atomic_load_explicit(&peak, memory_order_relaxed), was = top;
    for (size_t i = 0; i < count; i++) {
        const int16_t *a = in + i * t->lanes, *b = out + i * t->lanes;
        float x[COPIES] = {b[clean], inputs ? a[raw] : 0, inputs ? a[own] : 0};
        if (t->rate != 16000) {
            for (int c = 0; c < COPIES; c++) t->ring[c][t->at] = x[c];
            t->at = (t->at + 1) % TAPS;
            if (++t->phase < 3) continue;
            t->phase = 0;
            for (int c = 0; c < COPIES; c++) {
                x[c] = 0;
                for (unsigned k = 0; k < TAPS; k++) x[c] += fir[k] * t->ring[c][(t->at + k) % TAPS];
            }
        }
        x[CLEAN] *= MIC_TEE_GAIN;
        for (int c = 0; c < COPIES; c++)
            t->frame[c][t->filled] = (int16_t)lrintf(x[c] < -32768 ? -32768 : x[c] > 32767 ? 32767 : x[c]);
        uint32_t loud = (uint32_t)abs(t->frame[CLEAN][t->filled]);
        if (loud > top) top = loud;
        if (++t->filled < FRAME) continue;
        t->filled = 0;
        send_frame(t, inputs);
    }
    if (top > was) atomic_store_explicit(&peak, top, memory_order_relaxed);
}

static int32_t tee_process(effect_handle_t self, audio_buffer_t *in, audio_buffer_t *out) {
    tee_t *t = (tee_t *)self;
    int32_t rc = (*t->real)->process(t->real, in, out);
    atomic_fetch_add_explicit(&calls, 1, memory_order_relaxed);
    tee_t *none = NULL;
    if (atomic_load(&speaking) != t && !atomic_compare_exchange_strong(&speaking, &none, t)) return rc;
    int keep = errno;
    poll_ctl();
    if (!rc && out && out->s16 && t->format == AUDIO_FORMAT_PCM_16_BIT && t->lanes && (t->rate == 48000 || t->rate == 16000)) {
        record_rms(t, in ? in->s16 : NULL, out->s16, out->frameCount);
        copy_lanes(t, in && in->s16 != out->s16 ? in->s16 : NULL, out->s16, out->frameCount);
        if (atomic_load(&quiet_until) > now_ms())
            memset(out->s16, 0, out->frameCount * t->lanes * sizeof(int16_t));
    }
    errno = keep;
    return rc;
}

static int32_t tee_command(effect_handle_t self, uint32_t cmd, uint32_t size, void *data, uint32_t *reply_size, void *reply) {
    tee_t *t = (tee_t *)self;
    int32_t rc = (*t->real)->command(t->real, cmd, size, data, reply_size, reply);
    if (!rc && cmd == EFFECT_CMD_SET_CONFIG && data && size >= sizeof(effect_config_t)) {
        const buffer_config_t *c = &((const effect_config_t *)data)->outputCfg;
        if (!c->mask || (c->mask & EFFECT_CONFIG_SMP_RATE)) t->rate = c->samplingRate;
        if (!c->mask || (c->mask & EFFECT_CONFIG_CHANNELS))
            t->lanes = (uint32_t)__builtin_popcount(c->channels & 0x3fffffff);
        if (!c->mask || (c->mask & EFFECT_CONFIG_FORMAT)) t->format = c->format;
        atomic_store_explicit(&last_rate, t->rate, memory_order_relaxed);
        atomic_store_explicit(&last_lanes, t->lanes, memory_order_relaxed);
    }
    return rc;
}

static int32_t tee_descriptor(effect_handle_t self, effect_descriptor_t *d) {
    tee_t *t = (tee_t *)self;
    return (*t->real)->get_descriptor(t->real, d);
}

static int32_t tee_reverse(effect_handle_t self, audio_buffer_t *in, audio_buffer_t *out) {
    tee_t *t = (tee_t *)self;
    return (*t->real)->process_reverse(t->real, in, out);
}

static int32_t lib_create(const effect_uuid_t *uuid, int32_t session, int32_t io, effect_handle_t *handle) {
    pthread_once(&once, load_real);
    if (!real_lib || !handle) return -ENOSYS;
    tee_t *t = calloc(1, sizeof *t);
    if (!t) return -ENOMEM;
    int32_t rc = real_lib->create_effect(uuid, session, io, &t->real);
    if (rc || !t->real) {
        free(t);
        return rc ? rc : -EINVAL;
    }
    const struct effect_interface_s *r = *t->real;
    t->table = (struct effect_interface_s){
        r->process ? tee_process : NULL, r->command ? tee_command : NULL,
        r->get_descriptor ? tee_descriptor : NULL, r->process_reverse ? tee_reverse : NULL,
    };
    t->itfe = &t->table;
    *handle = (effect_handle_t)t;
    atomic_store(&speaking, t);
    return 0;
}

static int32_t lib_release(effect_handle_t handle) {
    tee_t *t = (tee_t *)handle;
    if (!t || !real_lib) return -EINVAL;
    tee_t *me = t;
    atomic_compare_exchange_strong(&speaking, &me, NULL);
    int32_t rc = real_lib->release_effect(t->real);
    free(t);
    return rc;
}

static int32_t lib_descriptor(const effect_uuid_t *uuid, effect_descriptor_t *d) {
    pthread_once(&once, load_real);
    return real_lib ? real_lib->get_descriptor(uuid, d) : -ENOSYS;
}

__attribute__((visibility("default"))) audio_effect_library_t AELI = {
    .tag = AUDIO_EFFECT_LIBRARY_TAG,
    .version = EFFECT_LIBRARY_VERSION,
    .name = "YandexVQE",
    .implementor = "Yandex",
    .create_effect = lib_create,
    .release_effect = lib_release,
    .get_descriptor = lib_descriptor,
};
