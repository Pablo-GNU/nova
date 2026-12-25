#include "ui/voice_view.h"
#include <stdio.h>
static uint16_t pixels[320 * 480];
static int frame(const voice_view *view)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    voice_view_draw(&c, view);
    for (size_t i = 0; i < 320 * 480; i++) {
        unsigned v = pixels[i];
        unsigned char rgb[3] = {
            (unsigned char)(((v >> 11) & 31) * 255 / 31),
            (unsigned char)(((v >> 5) & 63) * 255 / 63),
            (unsigned char)((v & 31) * 255 / 31)
        };
        if (fwrite(rgb, 1, 3, stdout) != 3) return 0;
    }
    return 1;
}
int main(void)
{
    voice_view view = {
        .volume = 70,
        .level = 65,
        .excerpt = "Aquí tienes la información solicitada. La respuesta continúa con "
                   "un texto adicional que demuestra cómo se presenta una respuesta larga.",
        .error = "No se pudo iniciar el micrófono. Inténtalo de nuevo.",
        .notice = "No te he oído"
    };
    for (int i = VOICE_IDLE; i <= VOICE_ERROR; i++) {
        view.screen = (voice_screen)i;
        if (!frame(&view)) return 1;
    }
    view.muted = 1;
    for (int i = VOICE_IDLE; i <= VOICE_ERROR; i++) {
        view.screen = (voice_screen)i;
        if (!frame(&view)) return 1;
    }
    view.screen = VOICE_LISTENING;
    view.muted = 0;
    view.follow_up = 1;
    if (!frame(&view)) return 1;
    return 0;
}
