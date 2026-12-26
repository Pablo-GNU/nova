#include "prelisten.h"
#include <string.h>

#define PREROLL_COPY_LIMIT_US 10000u

void prelisten_ring_init(prelisten_ring *ring, int16_t *storage, size_t capacity)
{
    ring->samples = storage;
    ring->capacity = capacity;
    ring->start = 0;
    ring->count = 0;
}

void prelisten_ring_write(prelisten_ring *ring, const int16_t *samples, size_t count)
{
    if (!ring->capacity) {
        return;
    }
    for (size_t i = 0; i < count; i++) {
        size_t position = (ring->start + ring->count) % ring->capacity;
        ring->samples[position] = samples[i];
        if (ring->count == ring->capacity) {
            ring->start = (ring->start + 1) % ring->capacity;
        } else {
            ring->count++;
        }
    }
}

size_t prelisten_ring_read(prelisten_ring *ring, int16_t *samples, size_t count)
{
    size_t read = count < ring->count ? count : ring->count;
    for (size_t i = 0; i < read; i++) {
        samples[i] = ring->samples[ring->start];
        ring->samples[ring->start] = 0;
        ring->start = (ring->start + 1) % ring->capacity;
    }
    ring->count -= read;
    return read;
}

void prelisten_ring_clear(prelisten_ring *ring)
{
    if (ring->capacity) {
        memset(ring->samples, 0, ring->capacity * sizeof(*ring->samples));
    }
    ring->start = 0;
    ring->count = 0;
}

int prelisten_wake_ready(size_t samples)
{
    return samples >= 12800u;
}

int prelisten_copy_ok(size_t samples, uint32_t elapsed_us)
{
    return !samples || elapsed_us < PREROLL_COPY_LIMIT_US;
}

int prelisten_route_frame(size_t *left, size_t count)
{
    if (*left) {
        *left = count >= *left ? 0 : *left - count;
        return 0;
    }
    return 1;
}

prelisten_action prelisten_resolve_adoption(prelisten_action action, int wake)
{
    return action == PRELISTEN_RESTART && wake ? PRELISTEN_END : action;
}

prelisten_action prelisten_event(prelisten_state *state, prelisten_input input,
                                 uint64_t now_ms, int healthy)
{
    if (input == PRELISTEN_WAKE) {
        if (state->active) {
            return PRELISTEN_KEEP;
        }
        state->active = 1;
        state->started_ms = now_ms;
        return PRELISTEN_START;
    }
    if (input == PRELISTEN_ACCEPT) {
        int adopt = state->active && healthy && now_ms - state->started_ms < 1900;
        state->active = 0;
        return adopt ? PRELISTEN_ADOPT : PRELISTEN_RESTART;
    }
    if (state->active && (input == PRELISTEN_CANCEL || !healthy ||
                          now_ms - state->started_ms >= 1900)) {
        state->active = 0;
        return PRELISTEN_STOP;
    }
    return PRELISTEN_KEEP;
}
