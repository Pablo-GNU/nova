#include "power_policy.h"

bool power_policy_screen_active(bool screen_on, bool screen_dim, bool continuous)
{
    return screen_on || (screen_dim && continuous);
}

power_mode power_policy_decide(power_policy_state *state, const power_policy_input *input,
                               uint32_t now_ms)
{
    bool busy = input->voice != POWER_VOICE_IDLE || input->link != POWER_LINK_CONNECTED ||
                input->wake || input->screen_active || input->recent_touch ||
                input->setup_open || input->trust_work;
    if (busy)
    {
        state->last_busy_ms = now_ms;
        state->mode = POWER_FULL;
    }
    else if ((uint32_t)(now_ms - state->last_busy_ms) >= 5000)
    {
        state->mode = POWER_IDLE;
    }
    return state->mode;
}
