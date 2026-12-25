#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include "nova_wake_features.h"
#include "wake_features_fixture.h"

#define SAMPLES 24000

static size_t allocation_number;
static size_t fail_allocation;
void *__real_malloc(size_t size);
void *__real_calloc(size_t count, size_t size);

void *__wrap_malloc(size_t size)
{
    ++allocation_number;
    return allocation_number == fail_allocation ? NULL : __real_malloc(size);
}

void *__wrap_calloc(size_t count, size_t size)
{
    ++allocation_number;
    return allocation_number == fail_allocation ? NULL : __real_calloc(count, size);
}

static void output(void *context, const int8_t values[40])
{
    size_t *pos = context;
    for (size_t i = 0; i < 40; ++i) {
        assert(*pos < sizeof(wake_features_fixture));
        assert(values[i] == wake_features_fixture[*pos]);
        ++*pos;
    }
}

int main(void)
{
    static int16_t pcm[SAMPLES];
    uint32_t rng = 1;
    uint32_t phase = 0;
    for (int i = 0; i < SAMPLES; ++i) {
        rng = 1664525u * rng + 1013904223u;
        if (i < 6000) {
            phase = (phase + 300 + (uint32_t)i / 4) & 65535;
            pcm[i] = (int16_t)((phase < 32768 ? phase : 65535 - phase) - 16384);
        } else if (i < 12000) {
            int value = ((int)(rng >> 16) - 32768) * (1 + (i - 6000) / 1500);
            pcm[i] = (int16_t)(value >= 0 ? value / 4 : -((-value + 3) / 4));
        } else if (i < 18000) {
            pcm[i] = 0;
        } else {
            pcm[i] = (i / 13) % 2 ? 32767 : -32768;
        }
    }
    const size_t blocks[] = {1, 80, 160, 333, SAMPLES};
    nova_wake_features state;
    allocation_number = 0;
    fail_allocation = 10;
    assert(!nova_wake_features_init(&state));
    allocation_number = 0;
    fail_allocation = 0;
    assert(nova_wake_features_init(&state));
    size_t initial_allocations = allocation_number;
    for (size_t b = 0; b < sizeof(blocks) / sizeof(blocks[0]); ++b) {
        for (int repeat = 0; repeat < 2; ++repeat) {
            size_t pos = 0;
            nova_wake_features_reset(&state);
            for (size_t i = 0; i < SAMPLES;) {
                size_t count = blocks[b];
                if (count > SAMPLES - i) {
                    count = SAMPLES - i;
                }
                nova_wake_features_process(&state, pcm + i, count, output, &pos);
                i += count;
            }
            assert(pos == sizeof(wake_features_fixture));
        }
    }
    assert(allocation_number == initial_allocations);
    nova_wake_features_free(&state);
    for (unsigned raw = 0; raw <= 65535; ++raw) {
        int8_t expected = raw < sizeof(wake_quantized_fixture) ?
            wake_quantized_fixture[raw] : 127;
        assert(nova_wake_features_quantize((uint16_t)raw) == expected);
    }
    puts("wake features passed");
    return 0;
}
