#ifndef NOVA_ENDPOINT_H
#define NOVA_ENDPOINT_H

#include <stddef.h>
#include <stdint.h>

typedef enum {
    NOVA_ENDPOINT_CONTINUE,
    NOVA_ENDPOINT_HEARD,
    NOVA_ENDPOINT_NOTHING
} nova_endpoint_result;

typedef struct {
    uint32_t blocks;
    uint32_t loud;
    int32_t started_ms;
    uint32_t floor_rms;
    uint32_t peak_rms;
} nova_endpoint_stats;

typedef struct {
    int64_t sum;
    uint64_t squares;
    uint64_t floor;
    uint32_t samples;
    uint32_t blocks;
    uint32_t no_speech_blocks;
    uint32_t silence;
    uint32_t history;
    uint32_t energies[10];
    uint32_t stable;
    uint32_t previous;
    uint32_t recent_energy[60];
    uint32_t recent_count;
    uint32_t recent_next;
    uint32_t diagnostic_loud;
    uint32_t diagnostic_peak_energy;
    uint32_t diagnostic_started_block;
    int started;
    nova_endpoint_result result;
} nova_endpoint_t;

/* The board resets and feeds captured audio for each utterance.
 * HEARD calls nova_voice_end(v, 1); NOTHING calls nova_voice_end(v, 0).
 * CONTINUE keeps capturing. */
/* no_speech_ms is rounded up to 20 ms blocks. Reset uses 6000 ms. */
void nova_endpoint_start(nova_endpoint_t *endpoint, uint32_t no_speech_ms);
void nova_endpoint_reset(nova_endpoint_t *endpoint);
void nova_endpoint_get_stats(const nova_endpoint_t *endpoint, nova_endpoint_stats *stats);
nova_endpoint_result nova_endpoint_feed(nova_endpoint_t *endpoint, const int16_t *samples,
                                        size_t count);

#endif
