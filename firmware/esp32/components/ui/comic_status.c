#include "ui/comic_status.h"

comic_status comic_status_map(const comic_status_input *in)
{
    if (!in || in->link != NOVA_LINK_CONNECTED || in->voice == NOVA_VOICE_OFFLINE) {
        return (comic_status){COMIC_OFFLINE, NULL, 0};
    }
    if (in->error_text) {
        return (comic_status){COMIC_ERROR, in->error_text, !in->muted};
    }
    switch (in->voice) {
    case NOVA_VOICE_IDLE:
        if (in->muted) {
            return (comic_status){COMIC_MUTED, NULL, 0};
        }
        if (in->clock_valid && (in->hour >= 23 || in->hour < 7) &&
            in->idle_ms >= 60000 && !in->notice_text) {
            return (comic_status){COMIC_NIGHT, NULL, 0};
        }
        return (comic_status){COMIC_IDLE, in->notice_text, 1};
    case NOVA_VOICE_LISTENING:
        return (comic_status){in->follow_up ? COMIC_FOLLOW_UP : COMIC_LISTENING, NULL,
                              !in->muted};
    case NOVA_VOICE_THINKING:
        return (comic_status){COMIC_THINKING, NULL, !in->muted};
    case NOVA_VOICE_SPEAKING:
        return (comic_status){COMIC_SPEAKING, NULL, !in->muted};
    default:
        return (comic_status){COMIC_OFFLINE, NULL, 0};
    }
}
