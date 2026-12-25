#include "nova/renewal.h"

#include <limits.h>

void nova_renewal_timer_start(nova_renewal_timer *timer, int64_t wall,
    uint64_t monotonic, int64_t seconds)
{
    timer->wall = wall;
    timer->monotonic = monotonic;
    timer->remaining = seconds;
}

int nova_renewal_timer_expired(nova_renewal_timer *timer, int64_t wall,
    uint64_t monotonic)
{
    uint64_t wall_elapsed = wall > timer->wall ? (uint64_t)wall - (uint64_t)timer->wall : 0;
    uint64_t mono_elapsed = monotonic > timer->monotonic ? monotonic - timer->monotonic : 0;
    uint64_t elapsed = wall_elapsed > mono_elapsed ? wall_elapsed : mono_elapsed;
    timer->wall = wall;
    if (elapsed > 0) {
        timer->monotonic = monotonic;
    }
    if (timer->remaining <= 0 || elapsed >= (uint64_t)timer->remaining) {
        timer->remaining = 0;
        return 1;
    }
    timer->remaining -= (int64_t)elapsed;
    return 0;
}

int nova_renewal_due(uint64_t minor, int64_t now, int64_t expiry, uint32_t jitter)
{
    uint64_t left;
    if (minor < 12) {
        return 0;
    }
    if (expiry <= now) {
        return 1;
    }
    left = (uint64_t)expiry - (uint64_t)now;
    return left <= UINT64_C(1728000) + jitter;
}

uint32_t nova_renewal_retry_delay(int unavailable, uint32_t jitter, int random_ok)
{
    if (!unavailable) {
        return 86400;
    }
    if (!random_ok || jitter > 600) {
        jitter = 600;
    }
    return 3600 + jitter;
}
