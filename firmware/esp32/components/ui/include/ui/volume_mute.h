#ifndef UI_VOLUME_MUTE_H
#define UI_VOLUME_MUTE_H

typedef struct { unsigned volume; unsigned restore; } volume_state;
void volume_mute_toggle(volume_state *s);
void volume_mute_set(volume_state *s, unsigned volume);
int volume_mute_active(const volume_state *s);
void volume_mute_load(volume_state *s, unsigned volume, unsigned restore);

#endif
