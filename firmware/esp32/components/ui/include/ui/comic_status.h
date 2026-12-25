#ifndef UI_COMIC_STATUS_H
#define UI_COMIC_STATUS_H

#include <stdint.h>
#include "nova/link.h"
#include "nova/voice.h"
#include "ui/comic_view.h"

typedef struct {
    nova_link_state link;
    nova_voice_state voice;
    int follow_up, muted, clock_valid, hour;
    const char *error_text, *notice_text;
    uint64_t idle_ms;
    int has_reply;
} comic_status_input;

typedef struct {
    comic_screen screen;
    const char *body;
    int accepts_press;
} comic_status;

comic_status comic_status_map(const comic_status_input *in);

#endif
