#include "nova/frame.h"
#include <string.h>
#include <stdint.h>

static void put32(uint8_t *p, uint32_t v) {
    p[0] = (uint8_t)(v >> 24); p[1] = (uint8_t)(v >> 16);
    p[2] = (uint8_t)(v >> 8); p[3] = (uint8_t)v;
}
static uint32_t get32(const uint8_t *p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) | p[3];
}
int nova_frame_encode(const nova_frame_t *f, uint8_t *out, size_t cap, size_t max, size_t *len) {
    if (!f || !out || !len || (f->kind != 1 && f->kind != 2) ||
        (f->payload_len && !f->payload) || f->payload_len > SIZE_MAX - 10 ||
        f->payload_len + 10 > cap || f->payload_len + 10 > max) return -1;
    out[0] = f->kind; out[1] = f->last ? 1 : 0;
    put32(out + 2, f->stream_id); put32(out + 6, f->seq);
    if (f->payload_len) memcpy(out + 10, f->payload, f->payload_len);
    *len = f->payload_len + 10;
    return 0;
}
int nova_frame_decode(const uint8_t *in, size_t len, size_t max, nova_frame_t *f) {
    if (!in || !f || len < 10 || len > max) return -1;
    f->kind = in[0]; f->last = (in[1] & 1) != 0;
    f->stream_id = get32(in + 2); f->seq = get32(in + 6);
    f->payload = in + 10; f->payload_len = len - 10;
    return 0;
}
void nova_stream_init(nova_stream_t *s, uint32_t id) {
    if (s) { s->stream_id = id; s->next_seq = 0; s->last = 0; s->exhausted = 0; }
}
int nova_stream_frame(nova_stream_t *s, const nova_frame_t *f) {
    if (!s || !f || s->last || s->exhausted || f->kind != 1 ||
        f->stream_id != s->stream_id || f->seq != s->next_seq ||
        (f->payload_len & 1) || (f->payload_len && !f->payload)) return -1;
    s->last = !!f->last;
    if (s->next_seq == UINT32_MAX) s->exhausted = 1;
    else ++s->next_seq;
    return 0;
}
int nova_stream_finish(const nova_stream_t *s) { return s && s->last ? 0 : -1; }
