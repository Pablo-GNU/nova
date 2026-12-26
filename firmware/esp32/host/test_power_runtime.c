#include <assert.h>
#include "power_runtime.h"

static int wifi_mode;
static int locked = 1;
static int wifi_calls;
static int lock_calls;
static int failures;
static int fail_wifi;
static int fail_lock;

static int wifi(void *ctx, int full)
{
    (void)ctx;
    wifi_calls++;
    if (fail_wifi)
    {
        return -10;
    }
    wifi_mode = full;
    return 0;
}

static int cpu(void *ctx, int full)
{
    (void)ctx;
    lock_calls++;
    if (fail_lock)
    {
        return -20;
    }
    locked = full;
    return 0;
}

static void failure(void *ctx, const char *operation, int error)
{
    (void)ctx;
    (void)operation;
    assert(error == -10 || error == -20);
    failures++;
}

int main(void)
{
    power_runtime runtime;
    power_runtime_ops ops = { wifi, cpu, failure, 0 };
    power_policy_input input = { .voice = POWER_VOICE_IDLE, .link = POWER_LINK_CONNECTED };
    wifi_mode = 1;
    power_runtime_init(&runtime, &ops, 0);
    power_runtime_tick(&runtime, &input, 5000);
    assert(runtime.state.mode == POWER_IDLE && !wifi_mode && !locked);
    assert(wifi_calls == 1 && lock_calls == 1);
    power_runtime_tick(&runtime, &input, 6000);
    assert(wifi_calls == 1 && lock_calls == 1);
    assert(power_runtime_raise(&runtime, 6001));
    assert(runtime.state.mode == POWER_FULL && wifi_mode && locked);
    assert(wifi_calls == 2 && lock_calls == 2);
    power_runtime_tick(&runtime, &input, 11001);
    assert(runtime.state.mode == POWER_IDLE);
    fail_wifi = 1;
    assert(!power_runtime_raise(&runtime, 11002));
    assert(runtime.state.mode == POWER_FULL && locked && failures == 1);
    fail_wifi = 0;
    assert(power_runtime_raise(&runtime, 11003));
    assert(wifi_mode && locked);
    fail_lock = 1;
    power_runtime_tick(&runtime, &input, 16003);
    assert(runtime.state.mode == POWER_FULL && wifi_mode && locked && failures == 2);
    fail_lock = 0;
    power_runtime_tick(&runtime, &input, 21003);
    assert(runtime.state.mode == POWER_IDLE && !wifi_mode && !locked);
    fail_lock = 1;
    assert(!power_runtime_raise(&runtime, 21004));
    assert(runtime.state.mode == POWER_FULL && wifi_mode && !locked && failures == 3);
    fail_lock = 0;
    assert(power_runtime_raise(&runtime, 21005));
    assert(runtime.state.mode == POWER_FULL && wifi_mode && locked);
    fail_wifi = 1;
    power_runtime_tick(&runtime, &input, 26005);
    assert(runtime.state.mode == POWER_FULL && wifi_mode && locked && failures == 4);
    fail_wifi = 0;
    power_runtime_tick(&runtime, &input, 31005);
    assert(runtime.state.mode == POWER_IDLE && !wifi_mode && !locked);
    return 0;
}
