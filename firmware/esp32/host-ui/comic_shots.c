#include "ui/comic_view.h"
#include "ui/comic_draw.h"
#include "ui/speech_scroll.h"

#include <stdio.h>

static uint16_t pixels[320 * 480];
static const char *idle_date;
static int idle_away;
static unsigned output_volume = 70;

static int frame(int gentleman, comic_screen screen, uint64_t now_ms, const char *body,
                 int first_line)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    comic_view view = {0};
    view.screen = screen;
    view.gentleman = gentleman;
    view.volume = output_volume;
    view.level = 3;
    view.body = body;
    view.first_line = first_line;
    view.away = idle_away;
    if (screen == COMIC_IDLE && idle_date) {
        view.time = "14:56";
        view.date = idle_date;
    }
    if (screen == COMIC_NIGHT) {
        view.time = "12:34";
        view.date = "Viernes, 25 de diciembre";
    }
    comic_view_draw(&c, &view, now_ms);
    for (size_t i = 0; i < 320 * 480; i++) {
        uint16_t value = pixels[i];
        unsigned char rgb[3] = {
            (unsigned char)(((value >> 11) & 31) * 255 / 31),
            (unsigned char)(((value >> 5) & 63) * 255 / 63),
            (unsigned char)((value & 31) * 255 / 31)
        };
        if (fwrite(rgb, 1, sizeof(rgb), stdout) != sizeof(rgb)) {
            return 1;
        }
    }
    return 0;
}

int main(void)
{
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
            uint64_t now_ms = (screen == COMIC_SPEAKING || screen == COMIC_NOTICE) ? 200 : 0;
            if (frame(gentle, (comic_screen)screen, now_ms, NULL, 0)) {
                return 1;
            }
        }
    }
    static const uint64_t thinking[] = {0, 467, 934};
    static const uint64_t speaking[] = {0, 200, 400};
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int index = 0; index < 3; index++) {
            if (frame(gentle, COMIC_THINKING, thinking[index], NULL, 0)) {
                return 1;
            }
        }
        for (int index = 0; index < 3; index++) {
            if (frame(gentle, COMIC_SPEAKING, speaking[index], NULL, 0)) {
                return 1;
            }
        }
    }
    const char *short_reply = "Bien, gracias por preguntar. ¿Qué tal tú?";
    const char *long_reply = "Mañana volveré a casa con muchas cosas para toda la familia. "
                             "Después podemos hablar de nuestros planes para el fin de semana.";
    if (frame(0, COMIC_SPEAKING, 200, short_reply, 0) ||
        frame(1, COMIC_SPEAKING, 200, short_reply, 0) ||
        frame(0, COMIC_SPEAKING, 200, long_reply, 0) ||
        frame(0, COMIC_SPEAKING, 200, NULL, 0) ||
        frame(0, COMIC_NOTICE, 200, "Ya es hora de salir.", 0) ||
        frame(0, COMIC_LISTENING, 0, NULL, 0)) {
        return 1;
    }
    const char *reply = "Para controlar el ordenador de casa, tienes que pedírmelo desde "
                        "el móvil o el PC: este dispositivo ha rechazado el acceso.";
    uint64_t offsets[128];
    int count = comic_text_lines(&comic_font_body, reply, 260, offsets, 128);
    uint64_t characters = 0;
    for (const unsigned char *p = (const unsigned char *)reply; *p; p++) {
        if ((*p & 0xc0) != 0x80) {
            characters++;
        }
    }
    speech_scroll scroll = {0};
    for (int i = 0; i < 5; i++) {
        int first = (int)speech_scroll_update(&scroll, (size_t)count, offsets, characters,
                                              (uint64_t)i * 25, 100, 3);
        if (frame(i % 2, COMIC_SPEAKING, 200, reply, first)) {
            return 1;
        }
    }
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int d = 0; d < 2; d++) {
            idle_date = d ? "Viernes, 25 de diciembre" : "Hoy";
            if (frame(gentle, COMIC_IDLE, 0, NULL, 0)) return 1;
        }
    }
    idle_away = 1;
    for (int gentle = 0; gentle < 2; gentle++) {
        if (frame(gentle, COMIC_IDLE, 0, NULL, 0)) return 1;
    }
    idle_away = 0;
    idle_date = "Hoy";
    if (frame(0, COMIC_IDLE, 0, NULL, 0)) return 1;
    output_volume = 0;
    if (frame(0, COMIC_IDLE, 0, NULL, 0)) return 1;
    return 0;
}
