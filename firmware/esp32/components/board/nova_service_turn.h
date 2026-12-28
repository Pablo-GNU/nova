#pragma once

#include <stdbool.h>
#include "nova/voice.h"

typedef struct {
    unsigned preroll_samples;
    unsigned copy_us;
    bool wake;
    int started;
    int drop_reason; /* 1: below cutoff, 2: voice busy */
} nova_service_wake_result;

nova_service_wake_result nova_service_turn_wake(nova_voice *voice, unsigned mean,
                                                 bool wake_protocol);
void nova_service_turn_press(nova_voice *voice);
bool nova_service_turn_starting(void);
