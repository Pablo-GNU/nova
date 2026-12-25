#include "ui/screen_policy.h"

void screen_policy_network(screen_policy *s, int up, uint32_t generation)
{
    if (!up || s->generation != generation) {
        s->has_event = 0;
        s->event = PAIR_PREPARING;
    }
    s->network = !!up;
    s->generation = generation;
}

int screen_policy_event(screen_policy *s, pair_screen event, int paired_now,
                        uint32_t generation, uint64_t now)
{
    if (!s->network || s->generation != generation) return 0;
    s->has_event = 1;
    s->event = event;
    if (event == PAIR_BOUND && paired_now && !s->paired_in_boot) {
        s->paired_in_boot = 1;
        s->dismissed = 0;
        s->bound_at_ms = now;
    }
    return 1;
}

void screen_policy_dismiss(screen_policy *s)
{
    s->dismissed = 1;
}

screen_choice screen_policy_choose(const screen_policy *s, int setup, uint64_t now)
{
    if (setup) return SCREEN_WIFI;
    if (!s->network) return SCREEN_IDLE;
    if (s->has_event && s->event == PAIR_BOUND &&
        (!s->paired_in_boot || s->dismissed || now - s->bound_at_ms >= 10000)) {
        return SCREEN_IDLE;
    }
    return SCREEN_PAIR;
}

pair_screen screen_policy_pair_screen(const screen_policy *s)
{
    return s->has_event ? s->event : PAIR_PREPARING;
}
