#include "ui/draw.h"
#include <stdint.h>
#include <stddef.h>
#include <limits.h>
#include <string.h>

static uint32_t next_cp(const char **s) {
    const unsigned char *p = (const unsigned char *)*s;
    unsigned c = *p++; uint32_t cp; int n;
    if (c < 0x80) { *s = (const char *)p; return c; }
    if (c >= 0xc2 && c <= 0xdf) { cp = c & 31; n = 1; }
    else if (c >= 0xe0 && c <= 0xef) { cp = c & 15; n = 2; }
    else if (c >= 0xf0 && c <= 0xf4) { cp = c & 7; n = 3; }
    else { *s = (const char *)p; return '?'; }
    for (int i = 0; i < n; i++) {
        unsigned b = p[i];
        if (!b || (b & 0xc0) != 0x80 || (i == 0 && ((c == 0xe0 && b < 0xa0) || (c == 0xed && b >= 0xa0) || (c == 0xf0 && b < 0x90) || (c == 0xf4 && b >= 0x90)))) { *s = (const char *)p; return '?'; }
        cp = (cp << 6) | (b & 63);
    }
    *s = (const char *)(p+n); return cp;
}

int ui_text_width(ui_font f, const char *s) {
    int w = ui_font_width(f), total = 0;
    if (!w || !s) return 0;
    while (*s) { next_cp(&s); if (total > INT_MAX-w) return INT_MAX; total += w; }
    return total;
}

void ui_canvas_init_stride(ui_canvas *canvas, uint16_t *pixels, int stride) {
    canvas->pixels = pixels;
    canvas->stride = stride;
    canvas->dirty_start = 0;
    canvas->dirty_count = 0;
    canvas->clip_left = 0;
    canvas->clip_top = 0;
    canvas->clip_right = 320;
    canvas->clip_bottom = 480;
}

void ui_canvas_init(ui_canvas *canvas, uint16_t *pixels) {
    ui_canvas_init_stride(canvas, pixels, 320);
}

void ui_canvas_dirty_rows(ui_canvas *canvas, int top, int bottom)
{
    int start = top & ~3;
    int end = (bottom + 3) & ~3;
    if (canvas->dirty_count) {
        int old_end = canvas->dirty_start + canvas->dirty_count;
        if (canvas->dirty_start < start) {
            start = canvas->dirty_start;
        }
        if (old_end > end) {
            end = old_end;
        }
    }
    canvas->dirty_start = start;
    canvas->dirty_count = end - start;
}

void ui_rect(ui_canvas *canvas, int x, int y, int width, int height, uint16_t color) {
    int64_t left = x, top = y, right = left + width, bottom = top + height;
    if (width <= 0 || height <= 0 || right <= 0 || bottom <= 0 || left >= 320 || top >= 480) return;
    if (left < 0) left = 0;
    if (top < 0) top = 0;
    if (right > 320) right = 320;
    if (bottom > 480) bottom = 480;
    if (left < canvas->clip_left) {
        left = canvas->clip_left;
    }
    if (top < canvas->clip_top) {
        top = canvas->clip_top;
    }
    if (right > canvas->clip_right) {
        right = canvas->clip_right;
    }
    if (bottom > canvas->clip_bottom) {
        bottom = canvas->clip_bottom;
    }
    if (left >= right || top >= bottom) {
        return;
    }
    int clipped_left = (int)left;
    int clipped_right = (int)right;
    int clipped_top = (int)top;
    int clipped_bottom = (int)bottom;
    int count = clipped_right - clipped_left;
    uint16_t *first = canvas->pixels + (size_t)clipped_top * (size_t)canvas->stride +
                      clipped_left;
    int col = 0;
    if (((uintptr_t)first & 3u) != 0 && col < count) {
        first[col++] = color;
    }
    uint32_t pair = (uint32_t)color | ((uint32_t)color << 16);
    for (; col + 1 < count; col += 2) {
        memcpy(first + col, &pair, sizeof(pair));
    }
    if (col < count) {
        first[col] = color;
    }
    for (int row = clipped_top + 1; row < clipped_bottom; row++) {
        uint16_t *dst = canvas->pixels + (size_t)row * (size_t)canvas->stride + clipped_left;
        memcpy(dst, first, (size_t)count * sizeof(*dst));
    }
    ui_canvas_dirty_rows(canvas, clipped_top, clipped_bottom);
}

void ui_text(ui_canvas *c, int x, int y, int max_w, ui_font f, const char *s, uint16_t color) {
    int w = ui_font_width(f), h = ui_font_height(f);
    if (!w || !s || max_w < w) return;
    int slots = max_w / w, truncated = ui_text_width(f, s) > max_w;
    for (int i = 0; i < slots && (*s || (truncated && i == slots-1)); i++) {
        uint32_t cp = truncated && i == slots-1 ? 0x2026 : next_cp(&s);
        const uint8_t *g = ui_glyph(f, cp);
        int64_t gx = (int64_t)x + (int64_t)i*w;
        if (gx >= 320) break;
        if (gx + w <= 0 || (int64_t)y + h <= 0 || y >= 480) continue;
        for (int row = 0; row < h; row++) for (int col = 0; col < w; col++)
            if ((g[row*((w+7)/8)+col/8] & (0x80 >> (col%8))) && gx+col >= 0 && gx+col < 320 && (int64_t)y+row >= 0 && (int64_t)y+row < 480)
                ui_rect(c, (int)(gx+col), y+row, 1, 1, color);
    }
}

void ui_text_centered(ui_canvas *c, int x, int y, int w, int h, ui_font f, const char *s, uint16_t color) {
    if (w <= 0 || h <= 0) return;
    int tw = ui_text_width(f,s); if (tw > w) tw = w;
    int64_t xx = (int64_t)x + (w-tw)/2, yy = (int64_t)y + ((int64_t)h-ui_font_height(f))/2;
    if (xx < INT_MIN || xx > INT_MAX || yy < INT_MIN || yy > INT_MAX) return;
    ui_text(c,(int)xx,(int)yy,w,f,s,color);
}

void ui_round_rect(ui_canvas *c, int x, int y, int w, int h, int r, uint16_t color) {
    if (w <= 0 || h <= 0) return;
    if (r < 0) r = 0;
    if (r > w/2) r = w/2;
    if (r > h/2) r = h/2;
    if (!r) { ui_rect(c,x,y,w,h,color); return; }
    int64_t left=x, top=y, right=left+w, bottom=top+h;
    int64_t y0=top < 0 ? 0 : top, y1=bottom > 480 ? 480 : bottom;
    int64_t x0=left < 0 ? 0 : left, x1=right > 320 ? 320 : right;
    for (int64_t py=y0; py<y1; py++) {
        int run=-1;
        for (int64_t px=x0; px<x1; px++) {
            int64_t dx = px < left+r ? left+r-px-1 : px >= right-r ? px-(right-r) : 0;
            int64_t dy = py < top+r ? top+r-py-1 : py >= bottom-r ? py-(bottom-r) : 0;
            int64_t cx = dx ? 2*dx+1 : 0, cy = dy ? 2*dy+1 : 0;
            int inside = cx*cx+cy*cy <= 4*(int64_t)r*r;
            if (inside && run<0) run=(int)px;
            if (!inside && run>=0) { ui_rect(c,run,(int)py,(int)px-run,1,color); run=-1; }
        }
        if (run>=0) ui_rect(c,run,(int)py,(int)x1-run,1,color);
    }
}
