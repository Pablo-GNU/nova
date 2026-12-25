#include "ui/comic_draw.h"

#include <limits.h>
#include <stdint.h>
#include <string.h>

#define RGB(r, g, b) ((uint16_t)((((r) >> 3) << 11) | (((g) >> 2) << 5) | ((b) >> 3)))

const comic_theme comic_theme_hood = {
    RGB(0x16, 0x0f, 0x20), RGB(0x26, 0x18, 0x3d), RGB(0x58, 0x3b, 0x77),
    RGB(0xff, 0xf9, 0xe8), RGB(0xbc, 0xf6, 0x6a), RGB(0xff, 0xff, 0xff),
    RGB(0xff, 0xad, 0x5c), RGB(0xdc, 0x8a, 0x38)
};
const comic_theme comic_theme_gentle = {
    RGB(0x06, 0x04, 0x07), RGB(0x10, 0x0a, 0x0f), RGB(0x56, 0x30, 0x40),
    RGB(0xf6, 0xef, 0xf3), RGB(0xf4, 0x38, 0x88), RGB(0xff, 0xff, 0xff),
    RGB(0xff, 0xad, 0x5c), RGB(0xdc, 0x8a, 0x38)
};

static uint32_t next_codepoint(const char **text)
{
    const unsigned char *p = (const unsigned char *)*text;
    unsigned c = *p++;
    uint32_t value;
    int count;
    if (c < 0x80) {
        *text = (const char *)p;
        return c;
    }
    if (c >= 0xc2 && c <= 0xdf) {
        value = c & 31;
        count = 1;
    } else if (c >= 0xe0 && c <= 0xef) {
        value = c & 15;
        count = 2;
    } else if (c >= 0xf0 && c <= 0xf4) {
        value = c & 7;
        count = 3;
    } else {
        *text = (const char *)p;
        return '?';
    }
    for (int i = 0; i < count; i++) {
        unsigned b = p[i];
        if (!b || (b & 0xc0) != 0x80 ||
            (i == 0 && ((c == 0xe0 && b < 0xa0) || (c == 0xed && b >= 0xa0) ||
                        (c == 0xf0 && b < 0x90) || (c == 0xf4 && b >= 0x90)))) {
            *text = (const char *)p;
            return '?';
        }
        value = (value << 6) | (b & 63);
    }
    *text = (const char *)(p + count);
    return value;
}

static const comic_glyph *lookup(const comic_font *font, uint32_t cp)
{
    if (!font || !font->glyphs) {
        return NULL;
    }
    for (unsigned i = 0; i < font->count; i++) {
        if (font->glyphs[i].codepoint == cp) {
            return &font->glyphs[i];
        }
    }
    if (cp != '?') {
        return lookup(font, '?');
    }
    return NULL;
}

int comic_text_width(const comic_font *font, const char *text)
{
    int width = 0;
    if (!text) {
        return 0;
    }
    while (*text) {
        const comic_glyph *glyph = lookup(font, next_codepoint(&text));
        if (glyph) {
            if (width > INT_MAX - glyph->advance) {
                return INT_MAX;
            }
            width += glyph->advance;
        }
    }
    return width;
}

static uint16_t blend(uint16_t bg, uint16_t fg, unsigned alpha)
{
    unsigned inv = 255 - alpha;
    unsigned r = (((bg >> 11) & 31) * inv + ((fg >> 11) & 31) * alpha + 127) / 255;
    unsigned g = (((bg >> 5) & 63) * inv + ((fg >> 5) & 63) * alpha + 127) / 255;
    unsigned b = ((bg & 31) * inv + (fg & 31) * alpha + 127) / 255;
    return (uint16_t)((r << 11) | (g << 5) | b);
}

static inline void pixel_clipped(uint16_t *dst, uint16_t color, unsigned alpha)
{
    if (alpha == 255) {
        *dst = color;
    } else if (alpha) {
        *dst = blend(*dst, color, alpha);
    }
}

static void draw_range(ui_canvas *canvas, int x, int y, int width, const comic_font *font,
                       const char *begin, const char *end, uint16_t color)
{
    if (!canvas || !canvas->pixels || !font || !begin || width <= 0) {
        return;
    }
    int64_t cursor = x;
    int64_t limit = (int64_t)x + width;
    while (begin < end && *begin && *begin != '\n') {
        const comic_glyph *glyph = lookup(font, next_codepoint(&begin));
        if (!glyph) {
            continue;
        }
        int64_t gx = cursor + glyph->x;
        int64_t gy = (int64_t)y + glyph->y;
        int64_t left = gx > x ? gx : x;
        int64_t right = gx + glyph->w < limit ? gx + glyph->w : limit;
        int64_t top = gy;
        int64_t bottom = gy + glyph->h;
        if (left < 0) {
            left = 0;
        }
        if (left < canvas->clip_left) {
            left = canvas->clip_left;
        }
        if (right > 320) {
            right = 320;
        }
        if (right > canvas->clip_right) {
            right = canvas->clip_right;
        }
        if (top < 0) {
            top = 0;
        }
        if (top < canvas->clip_top) {
            top = canvas->clip_top;
        }
        if (bottom > 480) {
            bottom = 480;
        }
        if (bottom > canvas->clip_bottom) {
            bottom = canvas->clip_bottom;
        }
        if (left < right && top < bottom) {
            for (int row = (int)top; row < bottom; row++) {
                uint16_t *dst = canvas->pixels + (size_t)row * canvas->stride + (int)left;
                unsigned source_row = (unsigned)(row - gy);
                int changed = 0;
                for (int col = (int)left; col < right; col++) {
                    unsigned source_col = (unsigned)(col - gx);
                    size_t offset = glyph->offset + source_row * ((glyph->w + 1u) / 2u) +
                                    source_col / 2u;
                    unsigned nibble = font->bits[offset];
                    nibble = source_col % 2 ? nibble & 15 : nibble >> 4;
                    pixel_clipped(dst++, color, nibble * 17);
                    changed |= nibble != 0;
                }
                if (changed) {
                    ui_canvas_dirty_rows(canvas, row, row + 1);
                }
            }
        }
        cursor += glyph->advance;
        if (cursor >= limit) {
            break;
        }
    }
}

void comic_text(ui_canvas *canvas, int x, int y, int width, const comic_font *font,
                const char *text, uint16_t color)
{
    if (text) {
        draw_range(canvas, x, y, width, font, text, text + strlen(text), color);
    }
}

void comic_text_center(ui_canvas *canvas, int x, int y, int width, const comic_font *font,
                       const char *text, uint16_t color)
{
    if (width <= 0) {
        return;
    }
    int size = comic_text_width(font, text);
    int offset = size < width ? (width - size) / 2 : 0;
    int64_t left = (int64_t)x + offset;
    if (left >= INT_MIN && left <= INT_MAX) {
        comic_text(canvas, (int)left, y, width - offset, font, text, color);
    }
}

static const char *line_end(const comic_font *font, const char *text, int width)
{
    const char *cursor = text;
    const char *space = NULL;
    int used = 0;
    while (*cursor && *cursor != '\n') {
        const char *next = cursor;
        const comic_glyph *glyph = lookup(font, next_codepoint(&next));
        int advance = glyph ? glyph->advance : 0;
        if (advance > width - used && cursor != text) {
            return space ? space : cursor;
        }
        if (advance > width - used) {
            return next;
        }
        used += advance;
        if (*cursor == ' ' || *cursor == '\t') {
            space = next;
        }
        cursor = next;
    }
    return *cursor == '\n' ? cursor + 1 : cursor;
}

int comic_text_lines(const comic_font *font, const char *text, int width,
                     uint64_t *offsets, int max)
{
    if (!font || !text || width <= 0) {
        return 0;
    }
    const char *cursor = text;
    uint64_t offset = 0;
    int count = 0;
    while (*cursor && count < INT_MAX) {
        if (offsets && count < max) {
            offsets[count] = offset;
        }
        const char *end = line_end(font, cursor, width);
        while (cursor < end) {
            next_codepoint(&cursor);
            offset++;
        }
        count++;
    }
    return count;
}

void comic_text_lines_draw(ui_canvas *canvas, int x, int y, int width, int first, int lines,
                           const comic_font *font, const char *text, uint16_t color)
{
    if (!font || !text || width <= 0 || first < 0 || lines <= 0) {
        return;
    }
    const char *cursor = text;
    for (int i = 0; i < first && *cursor; i++) {
        cursor = line_end(font, cursor, width);
    }
    for (int i = 0; i < lines && *cursor; i++) {
        const char *next = line_end(font, cursor, width);
        int64_t row = (int64_t)y + (int64_t)i * font->line_height;
        if (row >= INT_MIN && row <= INT_MAX) {
            draw_range(canvas, x, (int)row, width, font, cursor, next, color);
        }
        cursor = next;
    }
}

int comic_text_page(const comic_font *font, const char *text, int width, int lines, int page,
                    size_t *start, size_t *end)
{
    if (start) {
        *start = 0;
    }
    if (end) {
        *end = 0;
    }
    if (!font || !text || width <= 0 || lines <= 0 || page < 0) {
        return 0;
    }
    const char *cursor = text;
    int pages = 0;
    while (*cursor) {
        const char *first = cursor;
        for (int i = 0; i < lines && *cursor; i++) {
            cursor = line_end(font, cursor, width);
        }
        if (pages == page) {
            if (start) {
                *start = (size_t)(first - text);
            }
            if (end) {
                *end = (size_t)(cursor - text);
            }
        }
        if (pages == INT_MAX) {
            return pages;
        }
        pages++;
    }
    return pages;
}

void comic_text_page_draw(ui_canvas *canvas, int x, int y, int width, int lines,
                          const comic_font *font, const char *text, int page, uint16_t color)
{
    size_t start;
    size_t end;
    int count = comic_text_page(font, text, width, lines, page, &start, &end);
    if (page < 0 || page >= count) {
        return;
    }
    const char *cursor = text + start;
    const char *limit = text + end;
    for (int line = 0; line < lines && cursor < limit; line++) {
        const char *next = line_end(font, cursor, width);
        int64_t row = (int64_t)y + (int64_t)line * font->line_height;
        if (row >= INT_MIN && row <= INT_MAX) {
            draw_range(canvas, x, (int)row, width, font, cursor, next, color);
        }
        cursor = next;
    }
}

int comic_text_box(ui_canvas *canvas, int x, int y, int width, int lines, const comic_font *font,
                   const char *text, uint16_t color)
{
    if (!font || !text || width <= 0 || lines <= 0) {
        return 0;
    }
    int used = 0;
    while (*text && used < lines) {
        const char *end = line_end(font, text, width);
        int64_t row = (int64_t)y + (int64_t)used * font->line_height;
        if (row >= INT_MIN && row <= INT_MAX) {
            if (used == lines - 1 && *end) {
                int ellipsis = comic_text_width(font, "…");
                const char *cut = line_end(font, text, width > ellipsis ? width - ellipsis : 1);
                draw_range(canvas, x, (int)row, width, font, text, cut, color);
                int64_t pos = (int64_t)x + (width > ellipsis ? width - ellipsis : 0);
                if (pos >= INT_MIN && pos <= INT_MAX) {
                    comic_text(canvas, (int)pos, (int)row, width, font, "…", color);
                }
            } else {
                draw_range(canvas, x, (int)row, width, font, text, end, color);
            }
        }
        text = end;
        used++;
    }
    return used;
}

void comic_sprite(ui_canvas *canvas, int x, int y, const comic_image *image, comic_effect effect)
{
    if (!canvas || !canvas->pixels || !image || !image->rgb || !image->alpha) {
        return;
    }
    int64_t ox = (int64_t)x + image->x;
    int64_t oy = (int64_t)y + image->y;
    int64_t left = ox > canvas->clip_left ? ox : canvas->clip_left;
    int64_t top = oy > canvas->clip_top ? oy : canvas->clip_top;
    int64_t right = ox + image->w < canvas->clip_right ? ox + image->w : canvas->clip_right;
    int64_t bottom = oy + image->h < canvas->clip_bottom ? oy + image->h : canvas->clip_bottom;
    if (left < 0) {
        left = 0;
    }
    if (top < 0) {
        top = 0;
    }
    if (right > 320) {
        right = 320;
    }
    if (bottom > 480) {
        bottom = 480;
    }
    if (left >= right || top >= bottom) {
        return;
    }
    int width = (int)(right - left);
    for (int row = (int)top; row < bottom; row++) {
        size_t offset = (size_t)(row - oy) * image->w + (size_t)(left - ox);
        const uint16_t *rgb = image->rgb + offset;
        const uint8_t *alpha = image->alpha + offset;
        uint16_t *dst = canvas->pixels + (size_t)row * (size_t)canvas->stride + (int)left;
        int changed = 0;
        if (effect == COMIC_NORMAL || (effect != COMIC_GREY && effect != COMIC_DIM)) {
            for (int col = 0; col < width; col++) {
                unsigned a = alpha[col];
                if (a) {
                    dst[col] = a == 255 ? rgb[col] : blend(dst[col], rgb[col], a);
                    changed = 1;
                }
            }
        } else {
            for (int col = 0; col < width; col++) {
                unsigned a = alpha[col];
                if (a) {
                    uint16_t color = rgb[col];
                    unsigned red = (color >> 11) & 31;
                    unsigned green = (color >> 5) & 63;
                    unsigned blue = color & 31;
                    unsigned grey = (red * 154 + green * 150 + blue * 58) / 256;
                    if (effect == COMIC_DIM) {
                        grey /= 8;
                    }
                    color = (uint16_t)(((grey >> 1) << 11) | (grey << 5) | (grey >> 1));
                    dst[col] = a == 255 ? color : blend(dst[col], color, a);
                    changed = 1;
                }
            }
        }
        if (changed) {
            ui_canvas_dirty_rows(canvas, row, row + 1);
        }
    }
}

void comic_icon_draw(ui_canvas *canvas, int x, int y, const comic_icon *icon, uint16_t color)
{
    if (!canvas || !canvas->pixels || !icon || !icon->alpha) {
        return;
    }
    int64_t left = x;
    int64_t top = y;
    int64_t right = (int64_t)x + icon->w;
    int64_t bottom = (int64_t)y + icon->h;
    if (left < 0) {
        left = 0;
    }
    if (left < canvas->clip_left) {
        left = canvas->clip_left;
    }
    if (right > 320) {
        right = 320;
    }
    if (right > canvas->clip_right) {
        right = canvas->clip_right;
    }
    if (top < 0) {
        top = 0;
    }
    if (top < canvas->clip_top) {
        top = canvas->clip_top;
    }
    if (bottom > 480) {
        bottom = 480;
    }
    if (bottom > canvas->clip_bottom) {
        bottom = canvas->clip_bottom;
    }
    if (left >= right || top >= bottom) {
        return;
    }
    for (int row = (int)top; row < bottom; row++) {
        size_t offset = (size_t)(row - (int64_t)y) * icon->w + (size_t)(left - x);
        const uint8_t *alpha = icon->alpha + offset;
        uint16_t *dst = canvas->pixels + (size_t)row * canvas->stride + (int)left;
        int changed = 0;
        for (int col = 0; col < right - left; col++) {
            pixel_clipped(dst + col, color, alpha[col]);
            changed |= alpha[col] != 0;
        }
        if (changed) {
            ui_canvas_dirty_rows(canvas, row, row + 1);
        }
    }
}

static void rect64(ui_canvas *c, int64_t x, int64_t y, int64_t w, int64_t h, uint16_t color)
{
    int64_t right = x + w;
    int64_t bottom = y + h;
    if (w <= 0 || h <= 0 || right <= 0 || bottom <= 0 || x >= 320 || y >= 480) {
        return;
    }
    if (x < 0) {
        x = 0;
    }
    if (y < 0) {
        y = 0;
    }
    if (right > 320) {
        right = 320;
    }
    if (bottom > 480) {
        bottom = 480;
    }
    ui_rect(c, (int)x, (int)y, (int)(right - x), (int)(bottom - y), color);
}

void comic_background(ui_canvas *c, const comic_theme *t, int y0, int y1)
{
    if (!t || y1 <= y0) {
        return;
    }
    rect64(c, 0, y0, 320, (int64_t)y1 - y0, t->panel);
    int start = y0 < 0 ? 0 : y0;
    int end = y1 > 480 ? 480 : y1;
    if (start < c->clip_top) {
        start = c->clip_top;
    }
    if (end > c->clip_bottom) {
        end = c->clip_bottom;
    }
    int left = c->clip_left < 0 ? 0 : c->clip_left;
    int right = c->clip_right > 320 ? 320 : c->clip_right;
    if (left >= right) {
        return;
    }
    uint16_t dots[320];
    for (int x = 0; x < 320; x++) {
        dots[x] = x % 12 < 2 ? t->dot : t->panel;
    }
    for (int y = start; y < end; y++) {
        int phase = y % 12;
        if ((phase == 0 && y >= y0) || (phase == 1 && y - 1 >= start)) {
            memcpy(c->pixels + (size_t)y * (size_t)c->stride + left,
                   dots + left, (size_t)(right - left) * sizeof(*dots));
        }
    }
    if (end == y1 && end > start && (end - 1) % 12 == 0) {
        for (int x = 0; x < 320; x += 12) {
            rect64(c, x, end, 2, 1, t->dot);
        }
    }
}

void comic_stripes(ui_canvas *c, const comic_theme *t, int y0, int y1)
{
    if (!t || y1 <= y0) {
        return;
    }
    int start = y0 < 0 ? 0 : y0;
    int end = y1 > 480 ? 480 : y1;
    if (start < c->clip_top) {
        start = c->clip_top;
    }
    if (end > c->clip_bottom) {
        end = c->clip_bottom;
    }
    int left = c->clip_left < 0 ? 0 : c->clip_left;
    int right = c->clip_right > 320 ? 320 : c->clip_right;
    if (left >= right || start >= end) {
        return;
    }
    ui_rect(c, left, start, right - left, end - start, t->ink);
    for (int y = start; y < end; y++) {
        if (y == y0 || (int64_t)y == (int64_t)y1 - 1) {
            continue;
        }
        int phase = (int)(((int64_t)left + y - y0) % 22);
        uint16_t *dst = c->pixels + (size_t)y * (size_t)c->stride + left;
        for (int x = left; x < right; x++) {
            *dst++ = phase < 11 ? t->stripe : t->ink;
            phase++;
            if (phase == 22) {
                phase = 0;
            }
        }
    }
}

static void cut_panel(ui_canvas *c, int64_t x, int64_t y, int64_t w, int64_t h,
                      int cut, uint16_t color)
{
    if (w <= 0 || h <= 0) {
        return;
    }
    int64_t top = y < 0 ? 0 : y;
    int64_t bottom = y + h > 480 ? 480 : y + h;
    for (int64_t row = top; row < bottom; row++) {
        int64_t edge = row - y;
        if (y + h - 1 - row < edge) {
            edge = y + h - 1 - row;
        }
        int64_t inset = edge < cut ? cut - edge : 0;
        rect64(c, x + inset, row, w - inset * 2, 1, color);
    }
}

void comic_bubble(ui_canvas *c, const comic_theme *t, int x, int y, int w, int h, int tail_x,
                  int double_border)
{
    if (!t || w <= 0 || h <= 0) {
        return;
    }
    cut_panel(c, (int64_t)x + 4, (int64_t)y + 4, w, h, 5, t->ink);
    cut_panel(c, x, y, w, h, 5, t->ink);
    cut_panel(c, (int64_t)x + 4, (int64_t)y + 4, (int64_t)w - 8,
              (int64_t)h - 8, 2, t->white);
    cut_panel(c, (int64_t)x + 5, (int64_t)y + 5, (int64_t)w - 10,
              (int64_t)h - 10, 2, t->paper);
    if (double_border) {
        cut_panel(c, (int64_t)x + 7, (int64_t)y + 7, (int64_t)w - 14,
                  (int64_t)h - 14, 2, t->ink);
        cut_panel(c, (int64_t)x + 9, (int64_t)y + 9, (int64_t)w - 18,
                  (int64_t)h - 18, 1, t->paper);
    }
    for (int row = 0; row < 8; row++) {
        rect64(c, (int64_t)tail_x - 8 + row, (int64_t)y + h - 4 + row, 17 - row * 2, 1,
               t->paper);
    }
}

static void ellipse(ui_canvas *c, int64_t x, int64_t y, int64_t w, int64_t h, uint16_t color)
{
    if (w <= 0 || h <= 0) {
        return;
    }
    int64_t top = y < 0 ? 0 : y;
    int64_t bottom = y + h > 480 ? 480 : y + h;
    int64_t left = x < 0 ? 0 : x;
    int64_t right = x + w > 320 ? 320 : x + w;
    if (left >= right || top >= bottom) {
        return;
    }
    int64_t center = x + w / 2;
    if (center < left) {
        center = left;
    }
    if (center >= right) {
        center = right - 1;
    }
    int64_t first = center;
    int64_t last = center;
    for (int64_t yy = top; yy < bottom; yy++) {
        int64_t dy = ((yy - y) * 2 - h) * 1024 / h;
        int64_t remaining = 1048576 - dy * dy;
        int64_t dx = ((center - x) * 2 - w) * 1024 / w;
        if (dx * dx > remaining) {
            first = center;
            last = center;
            continue;
        }
        while (first < center) {
            dx = ((first - x) * 2 - w) * 1024 / w;
            if (dx * dx <= remaining) {
                break;
            }
            first++;
        }
        while (first > left) {
            dx = (((first - 1) - x) * 2 - w) * 1024 / w;
            if (dx * dx > remaining) {
                break;
            }
            first--;
        }
        while (last > center) {
            dx = ((last - x) * 2 - w) * 1024 / w;
            if (dx * dx <= remaining) {
                break;
            }
            last--;
        }
        while (last + 1 < right) {
            dx = (((last + 1) - x) * 2 - w) * 1024 / w;
            if (dx * dx > remaining) {
                break;
            }
            last++;
        }
        rect64(c, first, yy, last - first + 1, 1, color);
    }
}

void comic_cloud(ui_canvas *c, const comic_theme *t, int x, int y, int w, int h)
{
    if (!t || w <= 0 || h <= 0) {
        return;
    }
    for (int layer = 0; layer < 2; layer++) {
        uint16_t color = layer ? t->paper : t->ink;
        int inset = layer ? 4 : 0;
        ellipse(c, (int64_t)x + inset, (int64_t)y + h * 2LL / 5 + inset,
                (int64_t)w * 2 / 5 - inset * 2, (int64_t)h * 3 / 5 - inset * 2, color);
        ellipse(c, (int64_t)x + w / 12 + inset, (int64_t)y + h / 8 + inset,
                (int64_t)w * 2 / 5 - inset * 2, (int64_t)h * 4 / 5 - inset * 2, color);
        ellipse(c, (int64_t)x + w / 3 + inset, (int64_t)y + inset,
                (int64_t)w * 2 / 5 - inset * 2, (int64_t)h * 4 / 5 - inset * 2, color);
        ellipse(c, (int64_t)x + w * 3LL / 5 + inset, (int64_t)y + h / 8 + inset,
                (int64_t)w * 2 / 5 - inset * 2, (int64_t)h * 4 / 5 - inset * 2, color);
        ellipse(c, (int64_t)x + w * 2LL / 3 + inset, (int64_t)y + h * 2LL / 5 + inset,
                (int64_t)w / 3 - inset * 2, (int64_t)h * 3 / 5 - inset * 2, color);
        rect64(c, (int64_t)x + w / 5 + inset, (int64_t)y + h / 2,
               (int64_t)w * 3 / 5 - inset * 2, (int64_t)h / 2 - inset, color);
    }
    ellipse(c, (int64_t)x + w * 3LL / 4, (int64_t)y + h, 16, 16, t->ink);
    ellipse(c, (int64_t)x + w * 3LL / 4 + 3, (int64_t)y + h + 3, 10, 10, t->paper);
}

static void jagged(ui_canvas *c, int64_t x, int64_t y, int64_t w, int64_t h, uint16_t color)
{
    static const int points[][2] = {
        {0, 10}, {8, 10}, {10, 0}, {28, 6}, {36, 0}, {49, 7}, {63, 0},
        {70, 7}, {89, 0}, {92, 9}, {100, 11}, {97, 31}, {100, 45},
        {96, 62}, {100, 86}, {91, 87}, {89, 100}, {74, 94}, {59, 100},
        {47, 95}, {29, 100}, {19, 93}, {4, 98}, {5, 82}, {0, 74}, {4, 52}, {0, 36}
    };
    if (w <= 0 || h <= 0) {
        return;
    }
    int64_t left = x < 0 ? 0 : x;
    int64_t right = x + w > 320 ? 320 : x + w;
    int64_t top = y < 0 ? 0 : y;
    int64_t bottom = y + h > 480 ? 480 : y + h;
    if (left >= right || top >= bottom) {
        return;
    }
    for (int64_t py = top; py < bottom; py++) {
        int64_t v = (py - y) * 10000 / h;
        int64_t crossings[sizeof(points) / sizeof(points[0])];
        size_t used = 0;
        size_t count = sizeof(points) / sizeof(points[0]);
        for (size_t i = 0, j = count - 1; i < count; j = i++) {
            int64_t ax = points[i][0] * 100;
            int64_t ay = points[i][1] * 100;
            int64_t bx = points[j][0] * 100;
            int64_t by = points[j][1] * 100;
            if ((ay > v) != (by > v)) {
                int64_t threshold = ax + (bx - ax) * (v - ay) / (by - ay);
                int64_t lo = left;
                int64_t hi = right;
                while (lo < hi) {
                    int64_t mid = lo + (hi - lo) / 2;
                    int64_t u = (mid - x) * 10000 / w;
                    if (u < threshold) {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                size_t pos = used;
                while (pos > 0 && crossings[pos - 1] > lo) {
                    crossings[pos] = crossings[pos - 1];
                    pos--;
                }
                crossings[pos] = lo;
                used++;
            }
        }
        int inside = (int)(used % 2);
        int64_t start = left;
        for (size_t i = 0; i < used; i++) {
            if (inside && crossings[i] > start) {
                rect64(c, start, py, crossings[i] - start, 1, color);
            }
            start = crossings[i];
            inside = !inside;
        }
    }
}

void comic_burst(ui_canvas *c, const comic_theme *t, int x, int y, int w, int h)
{
    if (!t || w <= 0 || h <= 0) {
        return;
    }
    jagged(c, (int64_t)x + 4, (int64_t)y + 4, w, h, t->ink);
    jagged(c, x, y, w, h, t->paper);
}

void comic_button(ui_canvas *c, const comic_theme *t, int x, int y, int w, int h,
                  const char *label, comic_button_style style, int pressed)
{
    if (!t || w <= 0 || h <= 0) {
        return;
    }
    int offset = pressed ? 2 : 0;
    rect64(c, (int64_t)x + 3, (int64_t)y + 3, w, h, t->ink);
    rect64(c, (int64_t)x + offset, (int64_t)y + offset, w, h, t->ink);
    uint16_t fill = style == COMIC_BUTTON_PAPER ? t->paper : t->accent;
    if (style == COMIC_BUTTON_DISABLED) {
        fill = blend(t->paper, fill, 100);
    }
    rect64(c, (int64_t)x + offset + 3, (int64_t)y + offset + 3,
           (int64_t)w - 6, (int64_t)h - 6, fill);
    int64_t tx = (int64_t)x + offset;
    int64_t ty = (int64_t)y + offset + ((int64_t)h - comic_font_key.line_height) / 2;
    if (tx >= INT_MIN && tx <= INT_MAX && ty >= INT_MIN && ty <= INT_MAX) {
        comic_text_center(c, (int)tx, (int)ty, w, &comic_font_key, label, t->ink);
    }
}

void comic_meter(ui_canvas *c, uint16_t color, int x, int y, unsigned level)
{
    if (level > 3) {
        level = 3;
    }
    for (unsigned i = 0; i < level; i++) {
        int height = 4 + (int)i * 4;
        rect64(c, (int64_t)x + i * 8, (int64_t)y - height, 7, height, color);
    }
}

void comic_arcs(ui_canvas *c, uint16_t color, int x, int y, int mirrored, unsigned phase)
{
    for (int n = 0; n < 3; n++) {
        for (int dy = -13; dy <= 13; dy++) {
            int bend = dy * dy * 7 / 169;
            int64_t column = (int64_t)x + (mirrored ? -n * 16 + bend : n * 16 - bend);
            column += mirrored ? -(int)(phase % 3) : (int)(phase % 3);
            rect64(c, column, (int64_t)y + dy, 3, 1, color);
        }
    }
}

void comic_sparkle(ui_canvas *c, uint16_t color, int x, int y, int size)
{
    if (size <= 0) {
        return;
    }
    for (int layer = 0; layer < 2; layer++) {
        int offset = layer == 0 ? 2 : 0;
        int64_t center_y = (int64_t)y + offset;
        int64_t top = center_y - size;
        int64_t bottom = center_y + size;
        if (top < 0) {
            top = 0;
        }
        if (bottom > 479) {
            bottom = 479;
        }
        for (int64_t row = top; row <= bottom; row++) {
            int64_t distance = row > center_y ? row - center_y : center_y - row;
            int64_t half = (int64_t)size * (size - distance) / (size + distance * 3);
            rect64(c, (int64_t)x + offset - half, row, half * 2 + 1, 1,
                   layer == 0 ? 0 : color);
        }
    }
}
