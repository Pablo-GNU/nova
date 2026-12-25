#include "speech_total.h"

void speech_total_update(speech_total_state *state, uint32_t reply, uint32_t stream,
                         uint32_t played, uint32_t total, uint64_t *out_played,
                         uint64_t *out_total)
{
    if (!state->initialized || state->reply != reply) {
        state->base = 0;
        state->reply = reply;
        state->stream = stream;
        state->total = 0;
        state->initialized = 1;
    } else if (state->stream != stream) {
        state->base += state->total;
        state->stream = stream;
        state->total = 0;
    }
    state->total = total;
    *out_played = state->base + played;
    *out_total = total ? state->base + total : 0;
}
