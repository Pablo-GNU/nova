#include "selftest_audio.h"

void nova_wake_test_audio_init(nova_wake_test_audio *state)
{
    state->index = 0;
    state->rng = 0x12345678u;
    state->phase = 0;
}

/* Signed division rounds down to match Python's integer // operator. */
static int32_t floor_div(int32_t value, int32_t divisor)
{
    if (value < 0) {
        return -((-value + divisor - 1) / divisor);
    }
    return value / divisor;
}

int16_t nova_wake_test_audio_next(nova_wake_test_audio *state)
{
    uint32_t i = state->index++;
    int32_t value = 0;
    if (i >= 8000 && i < 24000) {
        state->rng ^= state->rng << 13;
        state->rng ^= state->rng >> 17;
        state->rng ^= state->rng << 5;
        int32_t amplitude = 3000 * (1 + (int32_t)((i - 8000) / 4000));
        value = floor_div(((int32_t)(state->rng >> 16) - 32768) * amplitude, 32768);
    } else if (i >= 24000 && i < 44000) {
        state->phase = (state->phase + 300 + (i - 24000) / 8) & 65535;
        int32_t triangle = state->phase < 32768 ? (int32_t)state->phase :
            (int32_t)(65535 - state->phase);
        value = floor_div((triangle - 16384) * 12000, 16384);
    }
    return (int16_t)value;
}
