#pragma once

#include <stdbool.h>
#include <stdint.h>

typedef enum { POWER_VOICE_OFFLINE, POWER_VOICE_IDLE, POWER_VOICE_LISTENING,
               POWER_VOICE_THINKING, POWER_VOICE_SPEAKING } power_voice;
typedef enum { POWER_LINK_DOWN, POWER_LINK_CONNECTING, POWER_LINK_CONNECTED } power_link;
typedef enum { POWER_FULL, POWER_IDLE } power_mode;
typedef struct {
    power_voice voice;
    power_link link;
    bool wake;
    bool screen_active;
    bool recent_touch;
    bool setup_open;
    bool trust_work;
} power_policy_input;
typedef struct {
    power_mode mode;
    uint32_t last_busy_ms;
} power_policy_state;

bool power_policy_screen_active(bool screen_on, bool screen_dim, bool continuous);
power_mode power_policy_decide(power_policy_state *state, const power_policy_input *input,
                               uint32_t now_ms);
