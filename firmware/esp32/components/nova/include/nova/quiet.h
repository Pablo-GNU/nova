#ifndef NOVA_QUIET_H
#define NOVA_QUIET_H

#include <stddef.h>
#include <stdint.h>

#define NOVA_QUIET_SCHEDULES 20
#define NOVA_QUIET_SKIPS 100
#define NOVA_QUIET_ENCODED_MAX 2048

typedef struct {
    char id[17];
    uint8_t days;
    uint16_t start;
    uint16_t end;
    uint8_t applies;
    uint8_t enabled;
} nova_quiet_schedule;

typedef struct {
    uint8_t schedule_index;
    uint64_t until_ms;
} nova_quiet_skip;

typedef struct {
    nova_quiet_schedule schedules[NOVA_QUIET_SCHEDULES];
    nova_quiet_skip skips[NOVA_QUIET_SKIPS];
    uint8_t schedule_count;
    uint8_t skip_count;
    uint8_t manual_on;
    uint8_t state_active;
    uint64_t state_until_ms;
    uint64_t revision;
} nova_quiet_config;

int nova_quiet_parse(nova_quiet_config *out, const char *json, size_t len,
    const char *device_id);
int nova_quiet_from_message(nova_quiet_config *out, const char *json, size_t len,
    const char *device_id);
int nova_quiet_active(const nova_quiet_config *config, int weekday, int minute, uint64_t now_ms);
int nova_quiet_now(const nova_quiet_config *config, int connected, int weekday, int minute,
    uint64_t now_ms);
/* Returns the encoded length, or -1. Decode leaves out unchanged on failure. */
int nova_quiet_encode(const nova_quiet_config *config, uint8_t *out, size_t capacity);
int nova_quiet_decode(nova_quiet_config *out, const uint8_t *data, size_t len);

#endif
