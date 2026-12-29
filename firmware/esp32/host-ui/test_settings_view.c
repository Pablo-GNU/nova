#include "ui/settings_view.h"
#include "ui/comic_draw.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static uint16_t pixels[320 * 480 + 2], expected[320 * 480];

static void row_test(ui_canvas *c, settings_view *v, const char *state, const char *name)
{
    const comic_theme *t = v->gentleman ? &comic_theme_gentle : &comic_theme_hood;
    ui_canvas reference;
    ui_canvas_init(&reference, expected);
    ui_rect(&reference, 0, 0, 320, 480, t->paper);
    comic_text(&reference, 17, 233, 286, &comic_font_title, "Tailscale", t->ink);
    comic_text(&reference, 17, 256, 286, &comic_font_body, state, t->ink);
    const comic_font *font = v->tailscale_name && comic_text_width(&comic_font_body, v->tailscale_name) > 286 ?
        &comic_font_label : &comic_font_body;
    comic_text(&reference, 17, 274, 286, font, name, t->ink);
    settings_view_draw(c, v);
    for (int y = 231; y < 303; y++) {
        if (memcmp(pixels + 1 + y * 320 + 17, expected + y * 320 + 17,
                   286 * sizeof(uint16_t)) != 0) {
            fprintf(stderr, "row mismatch: %s y=%d\n", state, y);
            assert(0);
        }
    }
}

static void text_row_test(const settings_view *v, int top, int bottom,
                          const char *title, const char *body)
{
    const comic_theme *t = v->gentleman ? &comic_theme_gentle : &comic_theme_hood;
    ui_canvas reference;
    ui_canvas_init(&reference, expected);
    ui_rect(&reference, 0, 0, 320, 480, t->paper);
    comic_text(&reference, 17, top + 4, 180, &comic_font_title, title, t->ink);
    int title_bottom = -1;
    for (int y = top + 2; y < bottom; y++) for (int x = 17; x < 197; x++)
        if (expected[y * 320 + x] != t->paper) title_bottom = y;
    assert(title_bottom >= 0);
    ui_rect(&reference, 0, 0, 320, 480, t->paper);
    comic_text(&reference, 17, top + 27, 180, &comic_font_body, body, t->ink);
    int body_top = bottom;
    for (int y = top + 2; y < bottom; y++) for (int x = 17; x < 197; x++)
        if (expected[y * 320 + x] != t->paper && y < body_top) body_top = y;
    assert(body_top > title_bottom + 1);
    comic_text(&reference, 17, top + 4, 180, &comic_font_title, title, t->ink);
    for (int y = top + 2; y < bottom; y++) {
        assert(memcmp(pixels + 1 + y * 320 + 17, expected + y * 320 + 17,
                      180 * sizeof(uint16_t)) == 0);
    }
    for (int y = top + 2; y <= top + 4; y++) for (int x = 17; x < 197; x++)
        assert(expected[y * 320 + x] == t->paper);
    for (int y = bottom - 3; y < bottom; y++) for (int x = 17; x < 197; x++)
        assert(expected[y * 320 + x] == t->paper);
}

static void glyphs(const comic_font *font)
{
    const unsigned cps[] = {0x2026, 0xb7, 0xf3, 0xe9, 0xed, 0xf1};
    for (unsigned j = 0; j < sizeof(cps)/sizeof(cps[0]); j++) {
        int found = 0;
        for (unsigned i = 0; i < font->count; i++) found |= font->glyphs[i].codepoint == cps[j];
        assert(found);
    }
}

int main(void)
{
    const int rects[][4] = {{254,12,50,44}, {208,69,46,44}, {260,69,46,44},
                            {214,124,90,44}, {214,179,90,44},
                            {214,308,90,44}, {214,363,90,44}, {145,12,100,44}};
    const int lines[] = {64,119,174,229,303,358,413};
    const int row[] = {0,0,1,2,4,5};
    assert(lines[0] - (rects[0][1] + rects[0][3] + 3) >= 3);
    for (int i = 1; i < 7; i++) {
        const int *r = rects[i];
        assert(r[1] - (lines[row[i-1]] + 2) >= 3);
        assert(lines[row[i-1]+1] - (r[1] + r[3] + 3) >= 3);
        for (int j = i + 1; j < 7; j++) {
            const int *s = rects[j];
            assert(r[0]+r[2]+3 <= s[0] || s[0]+s[2]+3 <= r[0] ||
                   r[1]+r[3]+3 <= s[1] || s[1]+s[3]+3 <= r[1]);
        }
    }
    fprintf(stderr, "domain body width: %d px\n", comic_text_width(&comic_font_body, "nova-terminal.tail123456.ts.net"));
    for (int y = 0; y < 480; y++) for (int x = 0; x < 320; x++) {
        int hit = 0;
        for (int i = 0; i < 8; i++) {
            const int *r = rects[i];
            if (x >= r[0] && x < r[0]+r[2] && y >= r[1] && y < r[1]+r[3]) {
                assert(!hit); hit = i+1;
                assert(r[3] >= 44);
            }
        }
        assert(settings_view_hit(x,y) == (settings_hit)hit);
    }
    assert(comic_text_width(&comic_font_title, "AJUSTES") <= 128);
    assert(comic_text_width(&comic_font_body, "Vínculos") <= 94);
    assert(settings_view_hit(-1,0) == SETTINGS_HIT_NONE);
    assert(settings_view_hit(320,0) == SETTINGS_HIT_NONE);
    glyphs(&comic_font_body); glyphs(&comic_font_label);
    assert(comic_text_width(&comic_font_label,
           "Conectado · fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff") <= 286);
    ui_canvas c;
    ui_canvas_init(&c, pixels + 1);
    pixels[0] = pixels[320*480+1] = 0x7357;
    settings_view v = {.volume=70, .network_name="Casa", .quiet_supported=1};
    for (int theme = 0; theme < 2; theme++) {
        v.gentleman = theme;
        settings_view_draw(&c, &v);
        const comic_theme *t = theme ? &comic_theme_gentle : &comic_theme_hood;
        for (int l = 0; l < 7; l++) for (int y = lines[l]; y < lines[l] + 2; y++)
            for (int x = 17; x < 303; x++) assert(pixels[1 + y * 320 + x] == t->dot);
        text_row_test(&v, lines[0], lines[1], "Volumen", "70 %");
        text_row_test(&v, lines[1], lines[2], "Micrófono", "Activo");
        text_row_test(&v, lines[2], lines[3], "Wi-Fi", "Casa");
        text_row_test(&v, lines[4], lines[5], "Avatar", theme ? "Gentleman" : "PabloGNU");
        text_row_test(&v, lines[5], lines[6], "No molestar", "Desactivado");
        const char *states[] = {"No disponible", "Sin conexión", "Conectando…", "Pendiente de aprobar", "Conectado · 100.64.0.8"};
        for (int i = 0; i < 5; i++) {
            v.tailscale = (settings_tailscale)i;
            v.tailscale_ip = "100.64.0.8";
            v.tailscale_name = "nova-terminal.tail123456.ts.net.";
            row_test(&c, &v, states[i], i == 4 ? "nova-terminal.tail123456.ts.net" : "");
        }
        v.tailscale_ip = NULL;
        row_test(&c, &v, "Conectado", "nova-terminal.tail123456.ts.net");
        v.tailscale_ip = "100.64.0.8"; v.tailscale_name = NULL;
        row_test(&c, &v, "Conectado · 100.64.0.8", "");
        v.tailscale_ip = NULL;
        row_test(&c, &v, "Conectado", "");
        char medium[37]; memset(medium, 'a', 36); medium[36] = 0;
        assert(comic_text_width(&comic_font_body, medium) > 286);
        assert(comic_text_width(&comic_font_label, medium) <= 286);
        v.tailscale_name = medium;
        row_test(&c, &v, "Conectado", medium);
        char longname[254]; memset(longname, 'a', 250); memcpy(longname+250, "é", 3);
        v.tailscale_ip = "100.64.0.8"; v.tailscale_name = longname;
        char truncated[254]; strcpy(truncated, longname);
        size_t n = strlen(truncated);
        while (comic_text_width(&comic_font_label, truncated) + comic_text_width(&comic_font_label, "…") > 286) {
            do { n--; } while (n && ((unsigned char)truncated[n] & 0xc0) == 0x80);
            truncated[n] = 0;
        }
        strcat(truncated, "…");
        row_test(&c, &v, "Conectado · 100.64.0.8", truncated);
        for (int j = 0; j < 126; j++) { longname[j * 2] = (char)0xc3; longname[j * 2 + 1] = (char)0xa9; }
        longname[252] = 0;
        strcpy(truncated, longname); n = strlen(truncated);
        while (comic_text_width(&comic_font_label, truncated) + comic_text_width(&comic_font_label, "…") > 286) {
            do { n--; } while (n && ((unsigned char)truncated[n] & 0xc0) == 0x80);
            truncated[n] = 0;
        }
        strcat(truncated, "…");
        row_test(&c, &v, "Conectado · 100.64.0.8", truncated);
        assert(pixels[0] == 0x7357 && pixels[320*480+1] == 0x7357);
        uint64_t hashes[5] = {0};
        v.tailscale = SETTINGS_TAILSCALE_UNAVAILABLE;
        for (int variant = 0; variant < 5; variant++) {
            v.quiet_supported = variant != 2;
            v.quiet = variant == 1;
            v.style_failed = variant == 3;
            v.quiet_failed = variant == 4;
            settings_view_draw(&c, &v);
            for (int p = 1; p <= 320*480; p++) hashes[variant] = hashes[variant] * 33 + pixels[p];
        }
        for (int a = 0; a < 5; a++) for (int b = a + 1; b < 5; b++)
            assert(hashes[a] != hashes[b]);
        v.quiet_supported = 1; v.quiet = v.style_failed = v.quiet_failed = 0;
    }
    puts("settings view: PASS");
    return 0;
}
