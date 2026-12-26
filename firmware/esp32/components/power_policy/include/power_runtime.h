#pragma once

#include "power_policy.h"

typedef struct {
    int (*wifi)(void *ctx, int full);
    int (*cpu)(void *ctx, int full);
    void (*failure)(void *ctx, const char *operation, int error);
    void *ctx;
} power_runtime_ops;

typedef struct {
    power_policy_state state;
    power_runtime_ops ops;
    bool wifi_full;
    bool cpu_full;
} power_runtime;

void power_runtime_init(power_runtime *runtime, const power_runtime_ops *ops, uint32_t now_ms);
void power_runtime_tick(power_runtime *runtime, const power_policy_input *input, uint32_t now_ms);
bool power_runtime_raise(power_runtime *runtime, uint32_t now_ms);
