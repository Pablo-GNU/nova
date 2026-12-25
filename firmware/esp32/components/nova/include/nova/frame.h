#ifndef NOVA_FRAME_H
#define NOVA_FRAME_H
#include <stddef.h>
#include <stdint.h>

#define NOVA_FRAME_HEADER_LEN 10u
#define NOVA_FRAME_DEFAULT_MAX 4096u

typedef struct {
    uint8_t kind;
    int last;
    uint32_t stream_id, seq;
    const uint8_t *payload;
    size_t payload_len;
} nova_frame_t;
typedef struct { uint32_t stream_id, next_seq; int last, exhausted; } nova_stream_t;
int nova_frame_encode(const nova_frame_t *, uint8_t *, size_t, size_t, size_t *);
int nova_frame_decode(const uint8_t *, size_t, size_t, nova_frame_t *);
void nova_stream_init(nova_stream_t *, uint32_t);
int nova_stream_frame(nova_stream_t *, const nova_frame_t *);
int nova_stream_finish(const nova_stream_t *);
#endif
