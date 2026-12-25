#ifndef NOVA_RENEWAL_H
#define NOVA_RENEWAL_H

#include <stdint.h>

typedef struct nova_renewal_timer {
    int64_t remaining;
    int64_t wall;
    uint64_t monotonic;
} nova_renewal_timer;

void nova_renewal_timer_start(nova_renewal_timer *timer, int64_t wall,
    uint64_t monotonic, int64_t seconds);
int nova_renewal_timer_expired(nova_renewal_timer *timer, int64_t wall,
    uint64_t monotonic);
int nova_renewal_due(uint64_t minor, int64_t now, int64_t expiry, uint32_t jitter);
uint32_t nova_renewal_retry_delay(int unavailable, uint32_t jitter, int random_ok);

#endif
