#include "ui/screen_policy.h"
#include <assert.h>
#include <stdio.h>
int main(void)
{
    screen_policy s = {0};
    assert(screen_policy_choose(&s, 1, 0) == SCREEN_WIFI);
    assert(screen_policy_choose(&s, 0, 0) == SCREEN_IDLE);
    screen_policy_network(&s, 1, 1);
    assert(screen_policy_choose(&s, 0, 0) == SCREEN_PAIR);
    assert(screen_policy_pair_screen(&s) == PAIR_PREPARING);
    for (int i = PAIR_PREPARING; i <= PAIR_ERROR; i++) {
        if (i == PAIR_BOUND) continue;
        assert(screen_policy_event(&s, (pair_screen)i, 0, 1, 1));
        assert(screen_policy_choose(&s, 0, 1) == SCREEN_PAIR);
        assert(screen_policy_pair_screen(&s) == (pair_screen)i);
        assert(screen_policy_choose(&s, 1, 1) == SCREEN_WIFI);
    }
    assert(screen_policy_event(&s, PAIR_BOUND, 0, 1, 10));
    assert(screen_policy_choose(&s, 0, 10) == SCREEN_IDLE);
    assert(screen_policy_event(&s, PAIR_READY, 0, 1, 11));
    screen_policy_network(&s, 1, 2);
    assert(screen_policy_pair_screen(&s) == PAIR_PREPARING);
    assert(!screen_policy_event(&s, PAIR_READY, 0, 1, 11));
    screen_policy_network(&s, 0, 2);
    assert(screen_policy_choose(&s, 0, 12) == SCREEN_IDLE);
    assert(!screen_policy_event(&s, PAIR_READY, 0, 1, 12));
    screen_policy_network(&s, 1, 3);
    assert(!screen_policy_event(&s, PAIR_READY, 0, 1, 13));
    assert(screen_policy_pair_screen(&s) == PAIR_PREPARING);
    assert(screen_policy_choose(&s, 0, 13) == SCREEN_PAIR);
    assert(screen_policy_event(&s, PAIR_BOUND, 1, 3, 100));
    assert(screen_policy_choose(&s, 0, 10099) == SCREEN_PAIR);
    assert(screen_policy_choose(&s, 0, 10100) == SCREEN_IDLE);
    screen_policy_dismiss(&s);
    assert(screen_policy_choose(&s, 0, 101) == SCREEN_IDLE);
    puts("screen policy: PASS");
    return 0;
}
