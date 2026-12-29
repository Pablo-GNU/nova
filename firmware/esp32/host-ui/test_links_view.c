#include "ui/links_view.h"
#include "ui/comic_draw.h"
#include "ui/qr_view.h"

static unsigned wipes;
void __real_qr_view_wipe(void);
void __wrap_qr_view_wipe(void) { wipes++; __real_qr_view_wipe(); }
#include <string.h>
#include <assert.h>
#include <stdio.h>

static links_action tap(links_view *v, links_hit hit)
{
    int x, y, w, h;
    assert(links_button_rect(v, hit, &x, &y, &w, &h));
    links_action a = links_touch(v, 1, x + w/2, y + h/2);
    assert(a.kind == LINKS_ACT_NONE);
    return links_touch(v, 0, x + w/2, y + h/2);
}
static int present(links_view *v, links_hit h)
{
    int x, y, w, z;
    return links_button_rect(v, h, &x, &y, &w, &z);
}
static void geometry(links_view *v)
{
    for (int i = LINKS_HIT_BACK; i <= LINKS_HIT_CONTINUE; i++) {
        int x,y,w,h;
        if (!links_button_rect(v, (links_hit)i, &x,&y,&w,&h)) continue;
        assert(x >= 0 && y >= 0 && w > 0 && h >= 44 && x+w <= 320 && y+h <= 480);
        for (int j = i+1; j <= LINKS_HIT_CONTINUE; j++) {
            int a,b,c,d;
            if (links_button_rect(v, (links_hit)j, &a,&b,&c,&d))
                assert(x+w <= a || a+c <= x || y+h <= b || b+d <= y);
        }
    }
}
static void transition_geometry(void)
{
    const links_hit homes[] = {LINKS_HIT_NOVA, LINKS_HIT_TAILSCALE, LINKS_HIT_ALL};
    links_view home = {.screen = LINKS_HOME, .nova_linked = 1, .tailscale_identity = 1};
    links_view confirm = {.screen = LINKS_CONFIRM};
    for (unsigned i = 0; i < 3; ++i) {
        int x,y,w,h,a,b,c,d;
        assert(links_button_rect(&home, homes[i], &x,&y,&w,&h));
        assert(links_button_rect(&confirm, LINKS_HIT_CONFIRM, &a,&b,&c,&d));
        assert(x+w <= a || a+c <= x || y+h <= b || b+d <= y);
    }
}
static const links_view *checking;
static const char *expected_text;
static int saw_expected;
void __real_comic_text(ui_canvas *, int, int, int, const comic_font *, const char *, uint16_t);
void __real_comic_text_center(ui_canvas *, int, int, int, const comic_font *, const char *, uint16_t);
int __real_comic_text_box(ui_canvas *, int, int, int, int, const comic_font *, const char *, uint16_t);
static void check_text(int x, int y, int w, int h)
{
    assert(x >= 0 && y >= 0 && x + w <= 320 && y + h <= 480);
    for (int i = LINKS_HIT_BACK; i <= LINKS_HIT_CONTINUE; i++) {
        int a,b,c,d;
        if (links_button_rect(checking, (links_hit)i, &a,&b,&c,&d))
            assert(x+w <= a || a+c <= x || y+h <= b || b+d <= y);
    }
}
void __wrap_comic_text(ui_canvas *c, int x, int y, int w, const comic_font *f, const char *s, uint16_t color)
{
    if (checking) { assert(comic_text_width(f, s) <= w); check_text(x,y,w,f->line_height); }
    __real_comic_text(c,x,y,w,f,s,color);
}
void __wrap_comic_text_center(ui_canvas *c, int x, int y, int w, const comic_font *f, const char *s, uint16_t color)
{
    if (checking) { assert(comic_text_width(f, s) <= w); check_text(x,y,w,f->line_height); }
    __real_comic_text_center(c,x,y,w,f,s,color);
}
int __wrap_comic_text_box(ui_canvas *c, int x, int y, int w, int max, const comic_font *f, const char *s, uint16_t color)
{
    if (checking) {
        if (expected_text && strcmp(s, expected_text) == 0) saw_expected = 1;
        int lines = comic_text_lines(f, s, w, NULL, 0);
        assert(lines <= max); check_text(x,y,w,lines*f->line_height);
    }
    return __real_comic_text_box(c,x,y,w,max,f,s,color);
}
static void draw_checked(ui_canvas *c, const links_view *v, int theme)
{
    checking = v; links_view_draw(c, v, theme); checking = NULL;
}
static uint16_t pixels[320 * 480], other[320 * 480];
static void drawing(void)
{
    const char *messages[] = {
        "Nova dejará de funcionar en esta placa hasta que la vincules otra vez desde el servidor.",
        "No funcionará fuera de casa hasta que apruebes la placa otra vez con el QR.",
        "Se quitarán Nova y Tailscale. Tus redes wifi se conservan.",
        "No se ha podido desvincular Nova ni Tailscale.",
        "Quita nova-terminal antigua en tu cuenta de Tailscale.",
        "Escanéalo con el móvil y aprueba la placa."
    };
    for (unsigned i = 0; i < sizeof(messages)/sizeof(messages[0]); i++) {
        uint64_t offsets[10];
        int n = comic_text_lines(&comic_font_body, messages[i], 250, offsets, 10);
        assert(n > 0 && n <= 6);
    }
    assert(comic_text_width(&comic_font_key, "Desvincular") <= 137);
    assert(comic_text_width(&comic_font_key, "Desvincular completo") <= 285);
    const unsigned glyphs[] = {0xcd, 0xed, 0xe1, 0xe9, 0xf3, 0xf1, 0x2026};
    const comic_font *fonts[] = {&comic_font_title, &comic_font_body, &comic_font_key};
    for (unsigned f = 0; f < sizeof(fonts)/sizeof(fonts[0]); f++)
        for (unsigned g = 0; g < sizeof(glyphs)/sizeof(glyphs[0]); g++) {
            int found = 0;
            for (unsigned i = 0; i < fonts[f]->count; i++) found |= fonts[f]->glyphs[i].codepoint == glyphs[g];
            assert(found);
        }
    int x,y,w,h; links_qr_rect(&x,&y,&w,&h);
    assert(w == 288 && h == 288 && x >= 0 && y >= 74 && x+w <= 320 && y+h <= 380);
    ui_canvas c; ui_canvas_init(&c, pixels);
    for (int theme = 0; theme < 2; theme++) {
        links_view v = {.screen = LINKS_QR, .login_url = "https://login.tailscale.com/a/0123456789abcdef0"};
        draw_checked(&c, &v, theme);
        ui_canvas reference; ui_canvas_init(&reference, other);
        const comic_theme *t = theme ? &comic_theme_gentle : &comic_theme_hood;
        ui_rect(&reference, 0, 0, 320, 480, t->paper);
        assert(qr_view_draw(&reference, x, y, w, h, v.login_url) > 0);
        int dark = 0;
        for (int yy = y; yy < y+h; yy++) for (int xx = x; xx < x+w; xx++) {
            assert(pixels[yy*320+xx] == other[yy*320+xx]);
            dark += pixels[yy*320+xx] == 0;
        }
        assert(dark > 0);
        memcpy(other, pixels, sizeof pixels);
        v.login_url = "https://login.tailscale.com/a/11111111111111111";
        draw_checked(&c, &v, theme);
        assert(memcmp(other, pixels, sizeof pixels) != 0);
        unsigned before = wipes;
        tap(&v, LINKS_HIT_BACK);
        assert(wipes == before + 1);
        links_update(&v); assert(wipes == before + 1);
        v.nova_linked = 1;
        draw_checked(&c, &v, theme); memcpy(other, pixels, sizeof pixels);
        v.pressed = LINKS_HIT_NOVA; draw_checked(&c, &v, theme);
        assert(memcmp(other, pixels, sizeof pixels) != 0);
        v.screen = LINKS_QR; v.login_url = "https://login.tailscale.com/a/0123456789abcdef0";
        draw_checked(&c, &v, theme); before = wipes;
        v.login_url = NULL; links_update(&v); assert(wipes == before + 1);
        links_update(&v); assert(wipes == before + 1);
        for (int state = SETTINGS_TAILSCALE_UNAVAILABLE; state <= SETTINGS_TAILSCALE_CONNECTED; state++) {
            v.screen = LINKS_HOME; v.tailscale = (settings_tailscale)state;
            v.nova_linked = 1; v.tailscale_identity = 1; v.tailscale_ip = "100.64.0.8";
            draw_checked(&c, &v, theme);
        }
        v.screen = LINKS_QR; v.login_url = NULL; v.tailscale = SETTINGS_TAILSCALE_LOGIN;
        draw_checked(&c, &v, theme);
        char long_url[240]; memset(long_url, 'x', sizeof long_url - 1); long_url[sizeof long_url - 1] = 0;
        v.login_url = long_url;
        expected_text = "No se ha podido crear el código."; saw_expected = 0;
        draw_checked(&c, &v, theme); assert(saw_expected); expected_text = NULL;
        v.tailscale = SETTINGS_TAILSCALE_CONNECTED; draw_checked(&c, &v, theme);
        v.screen = LINKS_FAILED; v.failed = LINKS_TARGET_TAILSCALE; v.done = LINKS_TARGET_NOVA;
        expected_text = "Nova desvinculada."; saw_expected = 0;
        draw_checked(&c, &v, theme); assert(saw_expected);
        v.failed = LINKS_TARGET_NOVA; v.done = LINKS_TARGET_TAILSCALE;
        expected_text = "Tailscale desvinculado."; saw_expected = 0;
        draw_checked(&c, &v, theme); assert(saw_expected); expected_text = NULL;
        for (int s = LINKS_CONFIRM; s <= LINKS_DONE; s++) for (unsigned target = 1; target <= 3; target++) {
            v.screen = (links_screen)s; v.targets = v.failed = v.done = target;
            draw_checked(&c, &v, theme);
            if (s == LINKS_CONFIRM || s == LINKS_FAILED) {
                assert(pixels[350 * 320 + 26] == t->paper);
                assert(pixels[350 * 320 + 174] == t->accent);
            }
        }
    }
}
int main(void)
{
    transition_geometry();
    drawing();
    links_view v = {0};
    links_open(&v);
    assert(v.screen == LINKS_HOME && present(&v, LINKS_HIT_BACK));
    assert(!present(&v, LINKS_HIT_NOVA) && !present(&v, LINKS_HIT_TAILSCALE));
    assert(!present(&v, LINKS_HIT_QR) && !present(&v, LINKS_HIT_ALL));
    v.tailscale = SETTINGS_TAILSCALE_OFF;
    assert(present(&v, LINKS_HIT_QR));
    assert(tap(&v, LINKS_HIT_BACK).kind == LINKS_ACT_CLOSE);
    assert(tap(&v, LINKS_HIT_QR).kind == LINKS_ACT_NONE && v.screen == LINKS_QR);
    assert(!present(&v, LINKS_HIT_CONTINUE)); geometry(&v);
    v.tailscale = SETTINGS_TAILSCALE_CONNECTED; links_update(&v);
    assert(present(&v, LINKS_HIT_CONTINUE));
    assert(tap(&v, LINKS_HIT_CONTINUE).kind == LINKS_ACT_NONE && v.screen == LINKS_HOME);
    v.nova_linked = 1; v.tailscale_identity = 1;
    v.tailscale = SETTINGS_TAILSCALE_LOGIN;
    assert(present(&v, LINKS_HIT_NOVA) && present(&v, LINKS_HIT_TAILSCALE));
    assert(present(&v, LINKS_HIT_QR) && present(&v, LINKS_HIT_ALL)); geometry(&v);
    int x,y,w,h; assert(links_button_rect(&v, LINKS_HIT_NOVA, &x,&y,&w,&h));
    links_touch(&v, 1, x+1,y+1); v.nova_linked = 0; links_update(&v);
    assert(links_touch(&v, 0, x+1,y+1).kind == LINKS_ACT_NONE && v.screen == LINKS_HOME);
    v.nova_linked = 1;
    links_touch(&v, 1, x+1,y+1);
    assert(links_touch(&v, 0, 0,479).kind == LINKS_ACT_NONE && v.screen == LINKS_HOME);
    assert(tap(&v, LINKS_HIT_ALL).kind == LINKS_ACT_NONE && v.screen == LINKS_CONFIRM);
    assert(v.targets == LINKS_TARGET_ALL); geometry(&v);
    assert(links_touch(&v, 0, 240,400).kind == LINKS_ACT_NONE && v.screen == LINKS_CONFIRM);
    links_action a = tap(&v, LINKS_HIT_CONFIRM);
    assert(a.kind == LINKS_ACT_RESET && a.targets == LINKS_TARGET_ALL && v.screen == LINKS_BUSY);
    assert(!present(&v, LINKS_HIT_BACK)); geometry(&v);
    links_result(&v, LINKS_TARGET_NOVA);
    assert(v.screen == LINKS_FAILED && v.done == LINKS_TARGET_NOVA && v.failed == LINKS_TARGET_TAILSCALE);
    geometry(&v); a = tap(&v, LINKS_HIT_RETRY);
    assert(a.kind == LINKS_ACT_RESET && a.targets == LINKS_TARGET_TAILSCALE && v.screen == LINKS_BUSY);
    links_result(&v, LINKS_TARGET_TAILSCALE);
    assert(v.screen == LINKS_DONE && v.done == LINKS_TARGET_ALL && v.failed == 0); geometry(&v);
    assert(tap(&v, LINKS_HIT_CONTINUE).kind == LINKS_ACT_CLOSE);
    links_open(&v); v.nova_linked = 0; v.tailscale_identity = 1;
    tap(&v, LINKS_HIT_ALL); assert(v.targets == LINKS_TARGET_TAILSCALE);
    tap(&v, LINKS_HIT_CANCEL); assert(v.screen == LINKS_HOME);
    tap(&v, LINKS_HIT_TAILSCALE); tap(&v, LINKS_HIT_CONFIRM);
    links_result(&v, 0); assert(v.screen == LINKS_FAILED && v.failed == LINKS_TARGET_TAILSCALE);
    tap(&v, LINKS_HIT_BACK); assert(v.screen == LINKS_HOME);
    tap(&v, LINKS_HIT_TAILSCALE); tap(&v, LINKS_HIT_CONFIRM);
    links_result(&v, LINKS_TARGET_TAILSCALE);
    assert(v.screen == LINKS_DONE); tap(&v, LINKS_HIT_CONTINUE); assert(v.screen == LINKS_QR);
    tap(&v, LINKS_HIT_BACK); assert(v.screen == LINKS_HOME);
    links_result(&v, LINKS_TARGET_ALL); assert(v.screen == LINKS_HOME);
    v.nova_linked = 1; v.tailscale_identity = 0;
    tap(&v, LINKS_HIT_ALL); assert(v.targets == LINKS_TARGET_NOVA);
    puts("links state: PASS");
    return 0;
}
