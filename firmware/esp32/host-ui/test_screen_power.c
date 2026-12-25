#include <assert.h>
#include "ui/screen_power.h"

static screen_power_output tick(screen_power *s, screen_power_input *i, uint64_t now)
{
    i->now_ms = now;
    return screen_power_tick(s, i);
}

int main(void)
{
    screen_power s = {0};
    screen_power_input i = {.clock_valid = true};
    assert(tick(&s, &i, 59999).level == SCREEN_ON);
    assert(tick(&s, &i, 60000).level == SCREEN_DIM);
    i.quiet = true;
    assert(tick(&s, &i, 60001).level == SCREEN_OFF);
    i.quiet = false;
    assert(tick(&s, &i, 60002).level == SCREEN_DIM);
    i.touch = true;
    screen_power_output out = tick(&s, &i, 60003);
    assert(out.level == SCREEN_ON && out.consume_touch);
    i.touch = false;
    i.last_activity_ms = 60003;
    i.quiet = true;
    assert(tick(&s, &i, 60004).level == SCREEN_ON);
    assert(tick(&s, &i, 120002).level == SCREEN_ON);
    assert(tick(&s, &i, 120003).level == SCREEN_OFF);
    i.touch = true;
    out = tick(&s, &i, 120004);
    assert(out.level == SCREEN_ON && out.consume_touch);
    i.touch = false;
    i.last_activity_ms = 120004;
    i.voice_active = true;
    assert(tick(&s, &i, 200000).level == SCREEN_ON);
    i.voice_active = false;
    assert(tick(&s, &i, 200001).level == SCREEN_ON);
    i.attention = true;
    assert(tick(&s, &i, 260000).level == SCREEN_OFF);
    i.quiet = false;
    assert(tick(&s, &i, 260001).level == SCREEN_ON);
    i.attention = false;
    assert(tick(&s, &i, 320000).level == SCREEN_ON);
    assert(tick(&s, &i, 320001).level == SCREEN_DIM);
    i.clock_valid = false;
    assert(tick(&s, &i, 320002).level == SCREEN_OFF);
    i.last_activity_ms = 320003;
    assert(tick(&s, &i, 320003).level == SCREEN_ON);
    i.needs_user = true;
    assert(tick(&s, &i, 380003).level == SCREEN_ON);
    assert(tick(&s, &i, 680002).level == SCREEN_ON);
    assert(tick(&s, &i, 680003).level == SCREEN_OFF);
    i.needs_user = false;
    tick(&s, &i, 680004);
    i.needs_user = true;
    assert(tick(&s, &i, 680005).level == SCREEN_ON);
    assert(SCREEN_DIM_PERCENT == 6);
    return 0;
}
