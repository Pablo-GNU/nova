#ifndef UI_VOICE_VIEW_H
#define UI_VOICE_VIEW_H
#include "ui/draw.h"
#include "ui/wifi_setup.h"
typedef enum { VOICE_IDLE, VOICE_LISTENING, VOICE_THINKING, VOICE_SPEAKING,
               VOICE_OFFLINE, VOICE_ERROR } voice_screen;
typedef enum { VOICE_BUTTON_NONE, VOICE_BUTTON_ACTION, VOICE_BUTTON_WIFI,
               VOICE_BUTTON_MINUS, VOICE_BUTTON_PLUS, VOICE_BUTTON_MUTE } voice_button;
typedef struct {
    voice_screen screen;
    const char *excerpt;
    const char *error;
    const char *notice;
    unsigned level;
    unsigned volume;
    int muted;
    int follow_up;
} voice_view;
typedef struct { voice_screen screen; voice_button button; int down; } voice_touch;
int voice_view_visible(int bound, int idle, int pair_preparing, int local_test);
wifi_rect voice_button_rect(voice_button button);
voice_button voice_view_hit(voice_screen screen, int x, int y);
void voice_touch_down(voice_touch *touch, voice_screen screen, int x, int y);
voice_button voice_touch_up(voice_touch *touch, voice_screen screen, int x, int y);
size_t voice_wrap(const char *text, char lines[3][160], int *truncated);
void voice_view_draw(ui_canvas *canvas, const voice_view *view);
#endif
