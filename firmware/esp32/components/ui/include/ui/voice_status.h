#ifndef UI_VOICE_STATUS_H
#define UI_VOICE_STATUS_H

#include "nova/link.h"
#include "nova/voice.h"
#include "ui/voice_view.h"

typedef struct {
    voice_screen screen;
    int accepts_press;
    const char *text;
} voice_status;

voice_status voice_status_map(nova_link_state link, nova_link_reason link_reason,
                              nova_voice_state voice, nova_voice_reason voice_reason,
                              int has_transcript, int has_reply, int muted);

#endif
