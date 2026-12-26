#include "power_runtime.h"

static bool set_cpu(power_runtime *runtime, bool full)
{
    if (runtime->cpu_full == full)
    {
        return true;
    }
    int error = runtime->ops.cpu(runtime->ops.ctx, full);
    if (error)
    {
        runtime->ops.failure(runtime->ops.ctx, "cpu", error);
        return false;
    }
    runtime->cpu_full = full;
    return true;
}

static bool set_wifi(power_runtime *runtime, bool full)
{
    if (runtime->wifi_full == full)
    {
        return true;
    }
    int error = runtime->ops.wifi(runtime->ops.ctx, full);
    if (error)
    {
        runtime->ops.failure(runtime->ops.ctx, "wifi", error);
        return false;
    }
    runtime->wifi_full = full;
    return true;
}

void power_runtime_init(power_runtime *runtime, const power_runtime_ops *ops, uint32_t now_ms)
{
    runtime->ops = *ops;
    runtime->state = (power_policy_state){ POWER_FULL, now_ms };
    runtime->cpu_full = true;
    runtime->wifi_full = true;
}

bool power_runtime_raise(power_runtime *runtime, uint32_t now_ms)
{
    runtime->state.mode = POWER_FULL;
    runtime->state.last_busy_ms = now_ms;
    bool cpu_ok = set_cpu(runtime, true);
    bool wifi_ok = set_wifi(runtime, true);
    return cpu_ok && wifi_ok;
}

void power_runtime_tick(power_runtime *runtime, const power_policy_input *input, uint32_t now_ms)
{
    power_mode wanted = power_policy_decide(&runtime->state, input, now_ms);
    if (wanted == POWER_FULL)
    {
        (void)set_cpu(runtime, true);
        (void)set_wifi(runtime, true);
        return;
    }
    if (!set_wifi(runtime, false) || !set_cpu(runtime, false))
    {
        (void)power_runtime_raise(runtime, now_ms);
    }
}
