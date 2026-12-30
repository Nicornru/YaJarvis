/* Вид библиотеки звукового эффекта Android 9: то, что нужно mic_tee.c, по описанию
 * hardware/audio_effect.h из AOSP (Apache-2.0). */
#pragma once
#include <stddef.h>
#include <stdint.h>

#define AUDIO_EFFECT_LIBRARY_TAG 0x41454C54u /* "AELT" */
#define EFFECT_LIBRARY_VERSION 0x00030000u   /* 3.0 */
#define EFFECT_CMD_SET_CONFIG 1u
#define AUDIO_FORMAT_PCM_16_BIT 1u
#define EFFECT_CONFIG_BUFFER   0x0001u
#define EFFECT_CONFIG_SMP_RATE 0x0002u
#define EFFECT_CONFIG_CHANNELS 0x0004u
#define EFFECT_CONFIG_FORMAT   0x0008u

typedef struct {
    uint32_t timeLow;
    uint16_t timeMid, timeHiAndVersion, clockSeq;
    uint8_t node[6];
} effect_uuid_t;

typedef struct {
    effect_uuid_t type, uuid;
    uint32_t apiVersion, flags;
    uint16_t cpuLoad, memoryUsage;
    char name[64], implementor[64];
} effect_descriptor_t;

typedef struct {
    size_t frameCount;
    union {
        void *raw;
        int16_t *s16;
    };
} audio_buffer_t;

typedef struct {
    audio_buffer_t buffer;
    uint32_t samplingRate, channels;
    struct {
        int32_t (*get)(void *, audio_buffer_t *);
        int32_t (*release)(void *, audio_buffer_t *);
        void *cookie;
    } provider;
    uint8_t format, accessMode;
    uint16_t mask;
} buffer_config_t;

typedef struct {
    buffer_config_t inputCfg, outputCfg;
} effect_config_t;

struct effect_interface_s;
typedef const struct effect_interface_s **effect_handle_t;

struct effect_interface_s {
    int32_t (*process)(effect_handle_t, audio_buffer_t *in, audio_buffer_t *out);
    int32_t (*command)(effect_handle_t, uint32_t cmd, uint32_t size, void *data, uint32_t *reply_size, void *reply);
    int32_t (*get_descriptor)(effect_handle_t, effect_descriptor_t *);
    int32_t (*process_reverse)(effect_handle_t, audio_buffer_t *in, audio_buffer_t *out);
};

typedef struct {
    uint32_t tag, version;
    const char *name, *implementor;
    int32_t (*create_effect)(const effect_uuid_t *, int32_t session, int32_t io, effect_handle_t *);
    int32_t (*release_effect)(effect_handle_t);
    int32_t (*get_descriptor)(const effect_uuid_t *, effect_descriptor_t *);
} audio_effect_library_t;
