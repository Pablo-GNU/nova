#include "prelisten.h"

prelisten_action prelisten_event(prelisten_state *state, prelisten_input input,
                                 uint64_t now_ms, int healthy)
{
    if (input == PRELISTEN_WAKE) {
        if (state->active) {
            return PRELISTEN_KEEP;
        }
        state->active = 1;
        state->started_ms = now_ms;
        return PRELISTEN_START;
    }
    if (input == PRELISTEN_ACCEPT) {
        int adopt = state->active && healthy && now_ms - state->started_ms < 1900;
        state->active = 0;
        return adopt ? PRELISTEN_ADOPT : PRELISTEN_RESTART;
    }
    if (state->active && (input == PRELISTEN_CANCEL || !healthy ||
                          now_ms - state->started_ms >= 1900)) {
        state->active = 0;
        return PRELISTEN_STOP;
    }
    return PRELISTEN_KEEP;
}
