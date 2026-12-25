#pragma once
#include <stdbool.h>
#include <stdint.h>

#define SCREEN_DIM_PERCENT 6

typedef enum { SCREEN_ON, SCREEN_DIM, SCREEN_OFF } screen_level;

typedef struct {
    uint64_t now_ms;
    uint64_t last_activity_ms;
    bool touch;
    bool voice_active;
    bool attention;
    bool quiet;
    bool clock_valid;
    bool needs_user;
} screen_power_input;

typedef struct {
    screen_level level;
    bool consume_touch;
} screen_power_output;

typedef struct {
    screen_level level;
    uint64_t attention_ms;
    uint64_t needs_user_ms;
    uint64_t wake_ms;
    bool attention_recent;
    bool needs_user_previous;
    bool wake_recent;
    bool initialized;
} screen_power;

/* Zero-initialize state. Times are monotonic milliseconds; touch is a press edge.
 * last_activity_ms is the latest touch or BOOT press, including wake-only touches.
 * voice_active denotes a user-started turn, including its follow-up.
 */
screen_power_output screen_power_tick(screen_power *state, const screen_power_input *input);

typedef struct {
    uint64_t next_ms;
    bool failed;
} screen_panel_retry;

/* A failed panel remains bright; retry recovery no more often than every five seconds. */
bool screen_panel_retry_failed(screen_panel_retry *state, uint64_t now_ms);
bool screen_panel_retry_due(screen_panel_retry *state, uint64_t now_ms);
void screen_panel_retry_recovered(screen_panel_retry *state);
