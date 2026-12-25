#include "ui/voice_view.h"
#include <stdio.h>
#include <string.h>

#define BG 0x0842
#define KEY 0x2965
#define ACCENT 0x05bf
#define WHITE 0xffff
#define MUTED 0x8c71
#define WARNING 0xfbe0
#define LINE_GLYPHS 36u

int voice_view_visible(int bound, int idle, int pair_preparing, int local_test)
{
    return local_test || (bound && (idle || pair_preparing));
}

wifi_rect voice_button_rect(voice_button button)
{
    switch (button) {
    case VOICE_BUTTON_ACTION: return (wifi_rect){20, 230, 280, 56};
    case VOICE_BUTTON_WIFI: return (wifi_rect){20, 410, 280, 56};
    case VOICE_BUTTON_MINUS: return (wifi_rect){20, 340, 64, 52};
    case VOICE_BUTTON_PLUS: return (wifi_rect){236, 340, 64, 52};
    case VOICE_BUTTON_MUTE: return (wifi_rect){136, 170, 48, 48};
    default: return (wifi_rect){0, 0, 0, 0};
    }
}

static int contains(wifi_rect r, int x, int y)
{
    return x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
}

voice_button voice_view_hit(voice_screen screen, int x, int y)
{
    for (int b = VOICE_BUTTON_WIFI; b <= VOICE_BUTTON_PLUS; b++) {
        if (contains(voice_button_rect((voice_button)b), x, y)) return (voice_button)b;
    }
    if (contains(voice_button_rect(VOICE_BUTTON_MUTE), x, y)) {
        return VOICE_BUTTON_MUTE;
    }
    if ((screen == VOICE_IDLE || screen == VOICE_LISTENING || screen == VOICE_THINKING ||
         screen == VOICE_SPEAKING || screen == VOICE_ERROR) &&
        contains(voice_button_rect(VOICE_BUTTON_ACTION), x, y)) return VOICE_BUTTON_ACTION;
    return VOICE_BUTTON_NONE;
}

void voice_touch_down(voice_touch *touch, voice_screen screen, int x, int y)
{
    touch->screen = screen;
    touch->button = voice_view_hit(screen, x, y);
    touch->down = 1;
}

voice_button voice_touch_up(voice_touch *touch, voice_screen screen, int x, int y)
{
    voice_button result = VOICE_BUTTON_NONE;
    if (touch->down && touch->screen == screen && touch->button == voice_view_hit(screen, x, y)) {
        result = touch->button;
    }
    touch->down = 0;
    touch->button = VOICE_BUTTON_NONE;
    return result;
}

static size_t glyph_bytes(const unsigned char *p)
{
    size_t n = 1;
    if (*p >= 0xc2 && *p <= 0xdf) n = 2;
    else if (*p >= 0xe0 && *p <= 0xef) n = 3;
    else if (*p >= 0xf0 && *p <= 0xf4) n = 4;
    for (size_t i = 1; i < n; i++) {
        if (!p[i] || (p[i] & 0xc0) != 0x80) return 1;
    }
    return n;
}

size_t voice_wrap(const char *text, char lines[3][160], int *truncated)
{
    memset(lines, 0, 3 * 160);
    if (truncated) *truncated = 0;
    if (!text || !*text) return 0;
    const unsigned char *cursor = (const unsigned char *)text;
    size_t count = 0;
    size_t offsets[LINE_GLYPHS + 1];
    size_t glyphs = 0;
    size_t bytes = 0;
    while (*cursor && count < 3) {
        while (*cursor == ' ') cursor++;
        if (!*cursor) break;
        bytes = 0;
        glyphs = 0;
        const unsigned char *last_space = NULL;
        size_t space_bytes = 0;
        while (*cursor && *cursor != '\n' && glyphs < LINE_GLYPHS) {
            size_t n = glyph_bytes(cursor);
            offsets[glyphs++] = bytes;
            if (*cursor == ' ') {
                last_space = cursor;
                space_bytes = bytes;
            }
            memcpy(lines[count] + bytes, cursor, n);
            bytes += n;
            cursor += n;
        }
        if (*cursor && *cursor != '\n' && glyphs == LINE_GLYPHS && last_space) {
            cursor = last_space + 1;
            bytes = space_bytes;
            glyphs = 0;
            size_t pos = 0;
            while (pos < bytes) {
                offsets[glyphs++] = pos;
                pos += glyph_bytes((const unsigned char *)lines[count] + pos);
            }
        } else if (*cursor == '\n') {
            cursor++;
        }
        while (bytes && lines[count][bytes - 1] == ' ') bytes--;
        lines[count][bytes] = 0;
        count++;
    }
    while (*cursor == ' ' || *cursor == '\n') cursor++;
    if (*cursor && count) {
        if (truncated) *truncated = 1;
        if (glyphs >= LINE_GLYPHS) bytes = offsets[LINE_GLYPHS - 1];
        while (bytes && lines[count - 1][bytes - 1] == ' ') bytes--;
        memcpy(lines[count - 1] + bytes, "…", 4);
    }
    return count;
}

static void button(ui_canvas *canvas, voice_button kind, const char *label)
{
    wifi_rect r = voice_button_rect(kind);
    ui_round_rect(canvas, r.x, r.y, r.w, r.h, 8, KEY);
    ui_text_centered(canvas, r.x, r.y, r.w, r.h, UI_FONT_24, label, WHITE);
}

static void text_lines(ui_canvas *canvas, const char *text)
{
    char lines[3][160];
    size_t count = voice_wrap(text, lines, NULL);
    for (size_t i = 0; i < count; i++) {
        ui_text(canvas, 16, 95 + (int)i * 24, 288, UI_FONT_16, lines[i], WHITE);
    }
}

static void meter(ui_canvas *canvas, unsigned level)
{
    if (level > 100) level = 100;
    ui_round_rect(canvas, 40, 130, 240, 24, 6, KEY);
    if (level) ui_round_rect(canvas, 40, 130, (int)(240 * level / 100), 24, 6, ACCENT);
}

static void microphone(ui_canvas *canvas, int muted)
{
    wifi_rect r = voice_button_rect(VOICE_BUTTON_MUTE);
    uint16_t color = muted ? WARNING : WHITE;
    ui_round_rect(canvas, r.x, r.y, r.w, r.h, 8, KEY);
    ui_round_rect(canvas, r.x + 19, r.y + 7, 10, 22, 5, color);
    ui_rect(canvas, r.x + 15, r.y + 20, 3, 10, color);
    ui_rect(canvas, r.x + 30, r.y + 20, 3, 10, color);
    ui_rect(canvas, r.x + 18, r.y + 30, 12, 3, color);
    ui_rect(canvas, r.x + 23, r.y + 33, 3, 5, color);
    ui_rect(canvas, r.x + 18, r.y + 38, 12, 3, color);
    if (muted) {
        for (int i = 0; i < 32; i++) {
            ui_rect(canvas, r.x + 8 + i, r.y + 8 + i, 3, 3, BG);
            ui_rect(canvas, r.x + 9 + i, r.y + 8 + i, 2, 2, color);
        }
    }
}

void voice_view_draw(ui_canvas *canvas, const voice_view *view)
{
    static const char *const titles[] = {
        "Toca para hablar", "Te escucho", "Pensando…", "Hablando",
        "Sin conexión con Nova", "Algo ha fallado"
    };
    unsigned screen = (unsigned)view->screen <= VOICE_ERROR ? (unsigned)view->screen : VOICE_ERROR;
    ui_rect(canvas, 0, 0, 320, 480, BG);
    const char *title = screen == VOICE_LISTENING && view->follow_up ?
                        "Te sigo escuchando" : titles[screen];
    ui_text_centered(canvas, 0, 10, 320, 56, UI_FONT_24, title, WHITE);
    if (screen == VOICE_IDLE && view->muted) {
        ui_text_centered(canvas, 0, 66, 320, 24, UI_FONT_16,
                         "Activa el micrófono para hablar", WHITE);
    }
    if (screen == VOICE_LISTENING) meter(canvas, view->level);
    if (screen == VOICE_SPEAKING) text_lines(canvas, view->excerpt);
    if (screen == VOICE_ERROR) text_lines(canvas, view->error);
    if ((screen == VOICE_IDLE || screen == VOICE_OFFLINE) &&
        !(screen == VOICE_IDLE && view->muted && view->notice &&
          !strcmp(view->notice, "Activa el micrófono para hablar"))) {
        text_lines(canvas, view->notice);
    }
    if (screen == VOICE_IDLE && view->muted) {
        wifi_rect r = voice_button_rect(VOICE_BUTTON_ACTION);
        ui_round_rect(canvas, r.x, r.y, r.w, r.h, 8, KEY);
        ui_text_centered(canvas, r.x, r.y, r.w, r.h, UI_FONT_24, "Hablar", MUTED);
    } else if (screen == VOICE_IDLE || screen == VOICE_ERROR) {
        button(canvas, VOICE_BUTTON_ACTION, "Hablar");
    } else if (screen == VOICE_LISTENING || screen == VOICE_THINKING) {
        button(canvas, VOICE_BUTTON_ACTION, "Cancelar");
    } else if (screen == VOICE_SPEAKING) {
        button(canvas, VOICE_BUTTON_ACTION, "Parar");
    }
    microphone(canvas, view->muted);
    if (view->muted) {
        ui_text_centered(canvas, 0, 296, 320, 32, UI_FONT_16,
                         "Micrófono silenciado", WARNING);
    }
    button(canvas, VOICE_BUTTON_MINUS, "-");
    button(canvas, VOICE_BUTTON_PLUS, "+");
    char value[24];
    unsigned volume = view->volume > 100 ? 100 : view->volume;
    snprintf(value, sizeof value, "Volumen %u%%", volume);
    ui_text_centered(canvas, 88, 340, 144, 52, UI_FONT_16, value, MUTED);
    button(canvas, VOICE_BUTTON_WIFI, "Cambiar wifi");
}
