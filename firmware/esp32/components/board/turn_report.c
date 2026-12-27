#include "turn_report.h"

#include <stdbool.h>
#include <stdio.h>
#include <string.h>

#define TAIL_SAMPLES 4800u

typedef struct {
    bool active;
    int wake;
    int mean;
    uint32_t sent;
    uint32_t preroll_count;
    uint32_t tail_count;
    size_t tail_start;
    size_t preroll_total;
    uint64_t preroll_squares;
    uint64_t tail_squares;
} turn_report;

static turn_report current;

static uint32_t integer_sqrt(uint64_t value)
{
    uint64_t result = 0;
    uint64_t bit = (uint64_t)1 << 62;
    while (bit > value)
    {
        bit >>= 2;
    }
    while (bit)
    {
        if (value >= result + bit)
        {
            value -= result + bit;
            result = (result >> 1) + bit;
        }
        else
        {
            result >>= 1;
        }
        bit >>= 2;
    }
    return (uint32_t)result;
}

bool turn_report_active(void)
{
    return current.active;
}

void turn_report_discard(void)
{
    memset(&current, 0, sizeof(current));
}

void turn_report_begin(int wake, unsigned mean, size_t preroll_total)
{
    if (current.active)
    {
        turn_report_end("replaced", NULL);
    }
    memset(&current, 0, sizeof(current));
    current.active = true;
    current.wake = !!wake;
    current.mean = (int)mean;
    current.preroll_total = preroll_total;
    current.tail_start = preroll_total > TAIL_SAMPLES ? preroll_total - TAIL_SAMPLES : 0;
}

void turn_report_preroll(const int16_t *samples, size_t count)
{
    if (!current.active || !samples)
    {
        return;
    }
    for (size_t i = 0; i < count && current.preroll_count < current.preroll_total; i++)
    {
        int32_t sample = samples[i];
        uint32_t square = (uint32_t)(sample * sample);
        current.preroll_squares += square;
        if (current.preroll_count >= current.tail_start)
        {
            current.tail_count++;
            current.tail_squares += square;
        }
        current.preroll_count++;
    }
}

void turn_report_sent(size_t count)
{
    if (current.active)
    {
        current.sent += (uint32_t)count;
    }
}

void turn_report_end(const char *reason, const nova_endpoint_stats *stats)
{
    if (!current.active)
    {
        return;
    }
    nova_endpoint_stats empty = { .started_ms = -1 };
    if (!stats)
    {
        stats = &empty;
    }
    unsigned rms = current.preroll_count ?
        integer_sqrt(current.preroll_squares / current.preroll_count) : 0;
    unsigned tail_rms = current.tail_count ?
        integer_sqrt(current.tail_squares / current.tail_count) : 0;
    char line[256];
    (void)snprintf(line, sizeof(line),
        "voice: turn wake=%d mean=%d end=%s blocks=%u loud=%u started_ms=%d "
        "floor_rms=%u peak_rms=%u pre_rms=%u pre_tail_rms=%u sent=%u",
        current.wake, current.mean, reason, (unsigned)stats->blocks, (unsigned)stats->loud,
        (int)stats->started_ms, (unsigned)stats->floor_rms, (unsigned)stats->peak_rms,
        rms, tail_rms, (unsigned)current.sent);
    current.active = false;
    turn_report_emit(line);
}
