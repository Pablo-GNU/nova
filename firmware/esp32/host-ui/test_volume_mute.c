#include "ui/volume_mute.h"
#include <assert.h>
#include <stdio.h>

int main(void)
{
    volume_state s;
    volume_mute_load(&s, 70, 0);
    volume_mute_toggle(&s);
    assert(volume_mute_active(&s) && s.restore == 70);
    volume_mute_set(&s, 0);
    assert(s.restore == 70);
    volume_mute_toggle(&s);
    assert(s.volume == 70 && s.restore == 0 && !volume_mute_active(&s));
    volume_mute_toggle(&s);
    volume_mute_set(&s, 25);
    assert(s.volume == 25 && s.restore == 0);
    volume_mute_set(&s, 500);
    assert(s.volume == 100 && s.restore == 0);
    volume_mute_set(&s, 0);
    volume_mute_toggle(&s);
    assert(s.volume == 70 && s.restore == 0);
    volume_mute_load(&s, 101, 80);
    assert(s.volume == 70 && s.restore == 0);
    volume_mute_load(&s, 0, 101);
    assert(s.volume == 0 && s.restore == 0);
    volume_mute_load(&s, 45, 80);
    assert(s.volume == 45 && s.restore == 0);
    volume_mute_load(&s, 0, 100);
    assert(s.volume == 0 && s.restore == 100);
    puts("volume mute: PASS");
    return 0;
}
