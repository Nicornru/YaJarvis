/* Host tests only. Android builds use the public NDK header instead. */
#include <stdint.h>
typedef int32_t aaudio_result_t;
typedef int32_t aaudio_stream_state_t;
typedef struct AAudioStreamBuilder AAudioStreamBuilder;
typedef struct AAudioStream AAudioStream;
enum { AAUDIO_OK = 0, AAUDIO_DIRECTION_OUTPUT = 0, AAUDIO_FORMAT_PCM_I16 = 1,
       AAUDIO_STREAM_STATE_STOPPING = 9, AAUDIO_STREAM_STATE_STOPPED = 10 };
