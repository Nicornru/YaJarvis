/* Synthetic VQE input only. No Quasar connection or microphone socket. */
#define _POSIX_C_SOURCE 200809L
#ifdef __APPLE__
#define _DARWIN_C_SOURCE 1
#endif
#include <assert.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>

enum { BLOCK = 2048, BLOCKS = 5, FRAME = 320 };
static uint8_t expected[BLOCKS * BLOCK];
static size_t frames;

static ssize_t check_frame(int fd, const void *buf, size_t len, int flags,
                           const struct sockaddr *dst, socklen_t dst_len) {
    (void)fd; (void)flags; (void)dst; (void)dst_len;
    assert(len == FRAME && frames < 32);
    assert(memcmp(buf, expected + frames * FRAME, FRAME) == 0);
    ++frames;
    return (ssize_t)len;
}

#define sendto check_frame
#define main vqe_bridge_main
#include "../vqe_bridge.c"
#undef main
#undef sendto

static void expect_channel_filter(void) {
    /* A named non-VQE channel comes before VQE. Rate is field 7, after PCM. */
    uint8_t packet[] = {
        10, 11, 8, 1, 18, 3, 'r', 'a', 'w', 26, 2, 1, 2,
        10, 12, 18, 3, 'v', 'q', 'e', 26, 2, 3, 4, 56, 0x80, 0x7d
    };
    const uint8_t *pcm;
    size_t len;
    int is_vqe;
    parse_io_audio_channels_vqe(packet, sizeof(packet), &pcm, &len, &is_vqe);
    assert(is_vqe && len == 2 && pcm[0] == 3 && pcm[1] == 4);
    packet[sizeof(packet) - 1] = 0x70; /* unsupported sample rate */
    parse_io_audio_channels_vqe(packet, sizeof(packet), &pcm, &len, &is_vqe);
    assert(!is_vqe);
    parse_io_audio_channels_vqe(packet, sizeof(packet) - 1, &pcm, &len, &is_vqe);
    assert(!is_vqe);
}

int main(void) {
    expect_channel_filter();
    /* A ramp of distinct little-endian samples catches reordered blocks. */
    for (size_t i = 0; i < sizeof(expected) / 2; ++i) {
        expected[2 * i] = (uint8_t)i;
        expected[2 * i + 1] = (uint8_t)(i >> 8);
    }

    uint8_t carry[CHUNK_BYTES];
    size_t carry_len = 0;
    int first_logged = 1;
    for (size_t i = 0; i < BLOCKS; ++i) {
        /* IOAudioChannelsData: field 1 = channel (2059 bytes),
         * channel field 2 = name, field 3 = 2048 bytes of PCM. */
        uint8_t packet[14 + BLOCK] = {
            0x0a, 0x8b, 0x10, 0x38, 0x80, 0x7d, 0x12, 3, 'v', 'q', 'e', 0x1a, 0x80, 0x10
        };
        memcpy(packet + 14, expected + i * BLOCK, BLOCK);
        const uint8_t *pcm;
        size_t len;
        int is_vqe;
        parse_io_audio_channels_vqe(packet, sizeof(packet), &pcm, &len, &is_vqe);
        assert(is_vqe && pcm && len == BLOCK);
        dgram_send_pcm(-1, NULL, 0, pcm, len, carry, &carry_len, &first_logged);
        assert(frames == (i + 1) * BLOCK / FRAME);
        assert(carry_len == (i + 1) * BLOCK % FRAME);
    }
    assert(frames == 32 && carry_len == 0);
    return 0;
}
