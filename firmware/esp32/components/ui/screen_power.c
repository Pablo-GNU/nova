#include "ui/screen_power.h"

bool screen_panel_retry_failed(screen_panel_retry *state, uint64_t now_ms)
{
    if (state->failed) {
        return false;
    }
    state->failed = true;
    state->next_ms = now_ms + 5000;
    return true;
}

bool screen_panel_retry_due(screen_panel_retry *state, uint64_t now_ms)
{
    if (!state->failed || now_ms < state->next_ms) {
        return false;
    }
    state->next_ms = now_ms + 5000;
    return true;
}

void screen_panel_retry_recovered(screen_panel_retry *state)
{
    state->failed = false;
}

static bool recent(uint64_t now, uint64_t then, uint64_t duration)
{
    return now >= then && now - then < duration;
}

screen_power_output screen_power_tick(screen_power *state, const screen_power_input *input)
{
    screen_power_output output = {0};
    output.consume_touch = state->initialized && state->level != SCREEN_ON && input->touch;
    if (input->touch || input->voice_active) {
        state->wake_ms = input->now_ms;
        state->wake_recent = true;
    }
    if (input->needs_user && !state->needs_user_previous) {
        state->needs_user_ms = input->now_ms;
    }
    state->needs_user_previous = input->needs_user;
    if (input->quiet) {
        state->attention_recent = false;
    } else if (input->attention) {
        state->attention_ms = input->now_ms;
        state->attention_recent = true;
    }
    bool active = recent(input->now_ms, input->last_activity_ms, 60000) ||
                  (state->wake_recent && recent(input->now_ms, state->wake_ms, 60000)) ||
                  (input->needs_user && recent(input->now_ms, state->needs_user_ms, 300000)) ||
                  (state->attention_recent && recent(input->now_ms, state->attention_ms, 60000));
    if (active) {
        output.level = SCREEN_ON;
    } else if (input->quiet || !input->clock_valid) {
        output.level = SCREEN_OFF;
    } else {
        output.level = SCREEN_DIM;
    }
    state->level = output.level;
    state->initialized = true;
    return output;
}
