#include <assert.h>
#include <stdbool.h>
#include <string.h>
#include "nova_service_turn.h"
#include "power_runtime.h"

static char trace[64];
static unsigned count;
static power_runtime runtime;
static int fail_cpu;
static int fail_wifi;
static int errors;
static bool accept = true;
static int start_result = 1;
static unsigned report_begins;
static int report_wake;
static unsigned report_mean;
static size_t report_preroll;

void nova_audio_report_begin(void)
{
}

void turn_report_discard(void)
{
}

bool turn_report_active(void)
{
    return false;
}

const nova_voice_info *nova_voice_status(const nova_voice *voice)
{
    (void)voice;
    return NULL;
}

void turn_report_begin(int wake, unsigned mean, size_t preroll)
{
    report_begins++;
    report_wake = wake;
    report_mean = mean;
    report_preroll = preroll;
}

static void record(char event)
{
    assert(count + 1 < sizeof(trace));
    trace[count++] = event;
    trace[count] = 0;
}

static int cpu(void *ctx, int full)
{
    (void)ctx;
    record(full ? 'C' : 'c');
    return full && fail_cpu ? -1 : 0;
}

static int wifi(void *ctx, int full)
{
    (void)ctx;
    record(full ? 'W' : 'w');
    return full && fail_wifi ? -2 : 0;
}

static void failure(void *ctx, const char *operation, int error)
{
    (void)ctx;
    (void)operation;
    assert(error == -1 || error == -2);
    errors++;
}

void power_board_raise(void)
{
    record('R');
    (void)power_runtime_raise(&runtime, 6000);
}

bool nova_audio_prelisten(bool allowed)
{
    record('O');
    return allowed;
}

void audio_preroll_stats(unsigned *samples, unsigned *copy_us)
{
    *samples = 12;
    *copy_us = 34;
}

bool nova_wake_accept(unsigned mean, bool checked)
{
    (void)mean;
    (void)checked;
    return accept;
}

int nova_voice_start(nova_voice *voice)
{
    (void)voice;
    record('S');
    return start_result;
}

int nova_voice_start_wake(nova_voice *voice)
{
    return nova_voice_start(voice);
}

void nova_voice_press(nova_voice *voice)
{
    (void)voice;
    record('S');
}

void nova_audio_mic(int on, unsigned no_speech_ms, bool wake)
{
    (void)on;
    (void)no_speech_ms;
    (void)wake;
    record('X');
}

static void run(int source, int failing)
{
    power_runtime_ops ops = { wifi, cpu, failure, 0 };
    power_policy_input input = { .voice = POWER_VOICE_IDLE, .link = POWER_LINK_CONNECTED };
    fail_cpu = 0;
    fail_wifi = 0;
    errors = 0;
    power_runtime_init(&runtime, &ops, 0);
    power_runtime_tick(&runtime, &input, 5000);
    assert(runtime.state.mode == POWER_IDLE);
    count = 0;
    trace[0] = 0;
    fail_cpu = failing == 1;
    fail_wifi = failing == 2;
    if (source == 0)
    {
        nova_service_wake_result result = nova_service_turn_wake(NULL, 200, true);
        assert(result.started == 1 && result.wake && result.preroll_samples == 12 && !result.drop_reason);
        assert(report_begins && report_wake == 1 && report_mean == 200 && report_preroll == 12);
        assert(strcmp(trace, "RCWOS") == 0);
    }
    else
    {
        nova_service_turn_press(NULL);
        assert(strcmp(trace, "RCWS") == 0);
    }
    assert(runtime.state.mode == POWER_FULL);
    assert(errors == (failing != 0));
    fail_cpu = 0;
    fail_wifi = 0;
    count = 0;
    trace[0] = 0;
    assert(power_runtime_raise(&runtime, 6001));
    assert(runtime.cpu_full && runtime.wifi_full);
    assert(strcmp(trace, failing == 1 ? "C" : failing == 2 ? "W" : "") == 0);
}

int main(void)
{
    for (int source = 0; source < 3; source++)
    {
        for (int failure_kind = 0; failure_kind < 3; failure_kind++)
        {
            run(source, failure_kind);
        }
    }
    power_runtime_ops ops = { wifi, cpu, failure, 0 };
    power_runtime_init(&runtime, &ops, 0);
    count = 0;
    trace[0] = 0;
    nova_service_wake_result result = nova_service_turn_wake(NULL, 200, false);
    assert(result.started == 1 && !result.wake && strcmp(trace, "RSO") == 0);
    accept = false;
    count = 0;
    trace[0] = 0;
    result = nova_service_turn_wake(NULL, 200, true);
    assert(result.started == 0 && result.drop_reason == 1 && strcmp(trace, "ROX") == 0);
    accept = true;
    start_result = 0;
    count = 0;
    trace[0] = 0;
    result = nova_service_turn_wake(NULL, 200, true);
    assert(result.started == 0 && result.drop_reason == 2 && strcmp(trace, "ROSX") == 0);
    return 0;
}
