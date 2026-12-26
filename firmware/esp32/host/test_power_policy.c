#include <assert.h>
#include <stdint.h>
#include "power_policy.h"

int main(void)
{
    power_policy_input input = { .voice = POWER_VOICE_IDLE, .link = POWER_LINK_CONNECTED };
    power_policy_state state = { .mode = POWER_FULL, .last_busy_ms = 100 };
    assert(power_policy_decide(&state, &input, 5099) == POWER_FULL);
    assert(power_policy_decide(&state, &input, 5100) == POWER_IDLE);
    input.wake = true;
    assert(power_policy_decide(&state, &input, 5101) == POWER_FULL);
    input.wake = false;
    assert(power_policy_decide(&state, &input, 10100) == POWER_FULL);
    assert(power_policy_decide(&state, &input, 10101) == POWER_IDLE);
    for (int i = POWER_VOICE_OFFLINE; i <= POWER_VOICE_SPEAKING; i++)
    {
        state.mode = POWER_IDLE;
        input.voice = (power_voice)i;
        if (i != POWER_VOICE_IDLE)
        {
            assert(power_policy_decide(&state, &input, 11000) == POWER_FULL);
        }
    }
    input.voice = POWER_VOICE_IDLE;
    for (int i = POWER_LINK_DOWN; i <= POWER_LINK_CONNECTING; i++)
    {
        state.mode = POWER_IDLE;
        input.link = (power_link)i;
        assert(power_policy_decide(&state, &input, 12000) == POWER_FULL);
    }
    input.link = POWER_LINK_CONNECTED;
    bool *flags[] = { &input.screen_active, &input.recent_touch, &input.setup_open,
                      &input.trust_work };
    for (unsigned i = 0; i < sizeof(flags) / sizeof(flags[0]); i++)
    {
        state.mode = POWER_IDLE;
        *flags[i] = true;
        assert(power_policy_decide(&state, &input, 13000) == POWER_FULL);
        *flags[i] = false;
    }
    state.mode = POWER_FULL;
    state.last_busy_ms = UINT32_MAX - 1000;
    assert(power_policy_decide(&state, &input, 3998) == POWER_FULL);
    assert(power_policy_decide(&state, &input, 3999) == POWER_IDLE);
    return 0;
}
