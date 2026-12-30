#ifndef UI_COMIC_VIEW_H
#define UI_COMIC_VIEW_H

#include <stdint.h>
#include "ui/draw.h"

typedef enum {
    COMIC_IDLE, COMIC_LISTENING, COMIC_THINKING, COMIC_SPEAKING, COMIC_FOLLOW_UP,
    COMIC_NOTICE, COMIC_APPROVAL, COMIC_MUTED, COMIC_OFFLINE, COMIC_ERROR, COMIC_NIGHT
} comic_screen;

typedef enum {
    COMIC_HIT_NONE, COMIC_HIT_ACTION, COMIC_HIT_VOLUME, COMIC_HIT_SILENCE, COMIC_HIT_MUTE,
    COMIC_HIT_SETTINGS
} comic_hit;

typedef struct {
    comic_screen screen;
    int gentleman;
    int muted;
    const char *title;
    const char *body;
    const char *time;
    const char *date;
    unsigned volume;
    unsigned level;
    int first_line;
    int pressed;
    int away;
} comic_view;

void comic_view_draw(ui_canvas *c, const comic_view *v, uint64_t now_ms);
/* Dirty rows, half-open: idle [208,236), listening [200,252), thinking [48,376),
 * talking [248,352).
 * Existing dirty rows are preserved. Returns zero when the frame is unchanged. */
int comic_view_animate(ui_canvas *c, const comic_view *v, uint64_t before_ms, uint64_t now_ms);
int comic_view_scroll(ui_canvas *c, const comic_view *v, uint64_t now_ms, int *y0, int *y1);
comic_hit comic_view_hit(const comic_view *v, int x, int y);

#endif
