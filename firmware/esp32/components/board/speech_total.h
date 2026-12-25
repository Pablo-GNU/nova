#ifndef BOARD_SPEECH_TOTAL_H
#define BOARD_SPEECH_TOTAL_H
#include <stdint.h>

typedef struct {
    uint64_t base;
    uint32_t reply;
    uint32_t stream;
    uint32_t total;
    int initialized;
} speech_total_state;

void speech_total_update(speech_total_state *state, uint32_t reply, uint32_t stream,
                         uint32_t played, uint32_t total, uint64_t *out_played,
                         uint64_t *out_total);
#endif
