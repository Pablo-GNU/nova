#include "ui/volume_mute.h"

void volume_mute_toggle(volume_state *s)
{
    if (s->volume) {
        s->restore = s->volume;
        s->volume = 0;
    } else {
        s->volume = s->restore ? s->restore : 70;
        s->restore = 0;
    }
}

void volume_mute_set(volume_state *s, unsigned volume)
{
    s->volume = volume > 100 ? 100 : volume;
    if (s->volume) s->restore = 0;
}

int volume_mute_active(const volume_state *s)
{
    return s->volume == 0;
}

void volume_mute_load(volume_state *s, unsigned volume, unsigned restore)
{
    s->volume = volume > 100 ? 70 : volume;
    s->restore = s->volume || restore > 100 ? 0 : restore;
}
