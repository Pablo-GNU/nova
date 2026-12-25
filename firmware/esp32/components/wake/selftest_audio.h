#ifndef NOVA_WAKE_SELFTEST_AUDIO_H
#define NOVA_WAKE_SELFTEST_AUDIO_H

#include <stdint.h>

typedef struct {
    uint32_t index;
    uint32_t rng;
    uint32_t phase;
} nova_wake_test_audio;

void nova_wake_test_audio_init(nova_wake_test_audio *state);
int16_t nova_wake_test_audio_next(nova_wake_test_audio *state);

#endif
