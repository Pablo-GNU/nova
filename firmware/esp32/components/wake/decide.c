#include "nova_wake.h"
#include <stdint.h>

void nova_wake_detector_init(nova_wake_detector *detector, uint8_t cutoff)
{
    *detector = (nova_wake_detector){ .cutoff = cutoff };
}

void nova_wake_reset(nova_wake_detector *detector)
{
    nova_wake_detector_init(detector, detector->cutoff);
}

bool nova_wake_decide(nova_wake_detector *detector, uint8_t output)
{
    if (detector->count == NOVA_WAKE_WINDOW) {
        detector->sum -= detector->values[detector->next];
    } else {
        detector->count++;
    }
    detector->values[detector->next] = output;
    detector->sum += output;
    detector->next = (detector->next + 1) % NOVA_WAKE_WINDOW;
    if (detector->refractory > 0) {
        detector->refractory--;
    }
    if (detector->count == NOVA_WAKE_WINDOW && detector->refractory == 0 &&
        detector->sum > (unsigned)detector->cutoff * NOVA_WAKE_WINDOW) {
        detector->refractory = 25;
        return true;
    }
    return false;
}

bool nova_wake_accept(unsigned mean, bool checked)
{
    return mean >= (checked ? NOVA_WAKE_CUTOFF : NOVA_WAKE_CUTOFF_UNCHECKED);
}

bool nova_wake_gate(const nova_wake_facts *facts, uint32_t now_ms)
{
    return facts->idle && facts->connected && !facts->muted && !facts->paused &&
           !facts->playing && !facts->follow_up &&
           (uint32_t)(now_ms - facts->playback_ended_ms) >= 300;
}

bool nova_wake_gate_is_open(const nova_wake_gate_state *state)
{
    return state->open;
}

bool nova_wake_gate_update(nova_wake_gate_state *state, nova_wake_detector *detector,
                           const nova_wake_facts *facts, uint32_t now_ms)
{
    if (!nova_wake_gate(facts, now_ms)) {
        state->open = false;
        return false;
    }
    if (!state->open) {
        state->open = true;
        state->ready = false;
        state->opened_ms = now_ms;
        nova_wake_reset(detector);
    }
    if (!state->ready && (uint32_t)(now_ms - state->opened_ms) >= 1000) {
        state->ready = true;
    }
    return state->ready;
}

void nova_wake_preroll_init(nova_wake_preroll *ring, int16_t *buffer, size_t capacity)
{
    *ring = (nova_wake_preroll){ .buffer = buffer, .capacity = capacity };
}

void nova_wake_preroll_start(nova_wake_preroll *ring)
{
    ring->head = 0;
    ring->count = 0;
    ring->lost = 0;
    ring->active = true;
}

void nova_wake_preroll_append(nova_wake_preroll *ring, const int16_t *samples, size_t count)
{
    if (!ring->active) {
        return;
    }
    for (size_t i = 0; i < count; i++) {
        if (ring->count == ring->capacity) {
            if (ring->lost < SIZE_MAX) {
                ring->lost++;
            }
        } else {
            size_t index = ring->head + ring->count;
            if (index >= ring->capacity) {
                index -= ring->capacity;
            }
            ring->buffer[index] = samples[i];
            ring->count++;
        }
    }
}

size_t nova_wake_preroll_read(nova_wake_preroll *ring, int16_t *out, size_t count)
{
    size_t read = 0;
    while (read < count && ring->count > 0) {
        out[read++] = ring->buffer[ring->head];
        ring->head++;
        if (ring->head == ring->capacity) {
            ring->head = 0;
        }
        ring->count--;
    }
    return read;
}

void nova_wake_preroll_end(nova_wake_preroll *ring)
{
    ring->head = 0;
    ring->count = 0;
    ring->lost = 0;
    ring->active = false;
}
