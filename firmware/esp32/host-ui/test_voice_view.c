#include "ui/voice_view.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
static uint16_t pixels[320 * 480 + 2];
static uint16_t previous[320 * 480];
int main(void)
{
    assert(voice_view_visible(0, 0, 0, 1));
    assert(voice_view_visible(1, 1, 0, 0));
    assert(voice_view_visible(1, 0, 1, 0));
    assert(!voice_view_visible(0, 1, 0, 0));
    assert(!voice_view_visible(1, 0, 0, 0));
    ui_canvas c;
    ui_canvas_init(&c, pixels + 1);
    pixels[0] = pixels[320 * 480 + 1] = 0x7357;
    voice_view view = {.screen = VOICE_IDLE, .volume = 50};
    voice_view_draw(&c, &view);
    memcpy(previous, pixels + 1, sizeof previous);
    view.notice = "No te he oído";
    voice_view_draw(&c, &view);
    assert(memcmp(previous, pixels + 1, sizeof previous));
    view.screen = VOICE_OFFLINE;
    view.notice = NULL;
    voice_view_draw(&c, &view);
    memcpy(previous, pixels + 1, sizeof previous);
    view.notice = "Revisa tu wifi";
    voice_view_draw(&c, &view);
    assert(memcmp(previous, pixels + 1, sizeof previous));
    view.notice = NULL;
    view.screen = VOICE_LISTENING;
    view.level = 75;
    voice_view_draw(&c, &view);
    assert(memcmp(previous, pixels + 1, sizeof previous));
    for (int i = VOICE_IDLE; i <= VOICE_ERROR; i++) {
        view.screen = (voice_screen)i;
        view.excerpt = "Esta respuesta contiene texto para mostrar en la pantalla.";
        view.error = "No se pudo usar el audio";
        voice_view_draw(&c, &view);
        assert(pixels[0] == 0x7357 && pixels[320 * 480 + 1] == 0x7357);
    }
    for (int b = VOICE_BUTTON_ACTION; b <= VOICE_BUTTON_PLUS; b++) {
        wifi_rect r = voice_button_rect((voice_button)b);
        assert(r.x >= 0 && r.y >= 0 && r.w > 0 && r.h > 0);
        assert(r.x + r.w <= 320 && r.y + r.h <= 480);
    }
    wifi_rect r = voice_button_rect(VOICE_BUTTON_PLUS);
    voice_touch touch = {0};
    voice_touch_down(&touch, VOICE_OFFLINE, r.x + 1, r.y + 1);
    assert(voice_touch_up(&touch, VOICE_OFFLINE, r.x + 1, r.y + 1) == VOICE_BUTTON_PLUS);
    voice_touch_down(&touch, VOICE_OFFLINE, r.x + 1, r.y + 1);
    assert(voice_touch_up(&touch, VOICE_OFFLINE, 0, 0) == VOICE_BUTTON_NONE);
    r = voice_button_rect(VOICE_BUTTON_ACTION);
    assert(voice_view_hit(VOICE_OFFLINE, r.x + 1, r.y + 1) == VOICE_BUTTON_NONE);
    assert(voice_view_hit(VOICE_THINKING, r.x + 1, r.y + 1) == VOICE_BUTTON_ACTION);
    assert(voice_view_hit(VOICE_ERROR, r.x + 1, r.y + 1) == VOICE_BUTTON_ACTION);
    voice_touch_down(&touch, VOICE_LISTENING, r.x + 1, r.y + 1);
    assert(voice_touch_up(&touch, VOICE_LISTENING, r.x + 1, r.y + 1) == VOICE_BUTTON_ACTION);
    voice_touch_down(&touch, VOICE_LISTENING, r.x + 1, r.y + 1);
    assert(voice_touch_up(&touch, VOICE_SPEAKING, r.x + 1, r.y + 1) == VOICE_BUTTON_NONE);
    assert(ui_text_width(UI_FONT_24, "Sin conexión con Nova") <= 320);
    assert(ui_text_width(UI_FONT_24, "Algo ha fallado") <= 320);
    char lines[3][160];
    int truncated = 0;
    const char *long_text =
        "La información está aquí y sigue con una frase bastante larga que ocupa más de tres "
        "líneas en esta pantalla para comprobar la presentación correcta del texto visible.";
    size_t count = voice_wrap(long_text, lines, &truncated);
    assert(count == 3 && truncated);
    for (size_t i = 0; i < count; i++) assert(ui_text_width(UI_FONT_16, lines[i]) <= 288);
    assert(strstr(lines[2], "…") != NULL);
    assert(voice_wrap("Hola", lines, &truncated) == 1 && !truncated);
    assert(!strcmp(lines[0], "Hola"));
    puts("voice view: PASS");
    return 0;
}
