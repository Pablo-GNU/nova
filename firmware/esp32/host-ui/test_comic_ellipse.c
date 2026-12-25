#include "../components/ui/comic_draw.c"

#include <assert.h>
#include <stdio.h>

static uint16_t pixels[320 * 480];

int main(void)
{
    ui_canvas canvas;
    ui_canvas_init(&canvas, pixels);
    for (int w = 1; w <= 100; w += 3) {
        for (int h = 1; h <= 90; h += 5) {
            for (int position = 0; position < 3; position++) {
                int x = position == 0 ? 10 : position == 1 ? -20 : 300;
                int y = position == 0 ? 10 : position == 1 ? -10 : 460;
                memset(pixels, 0, sizeof(pixels));
                ellipse(&canvas, x, y, w, h, 0xffff);
                for (int yy = 0; yy < 480; yy++) {
                    for (int xx = 0; xx < 320; xx++) {
                        int inside = 0;
                        if (xx >= x && xx < x + w && yy >= y && yy < y + h) {
                            int64_t dx = ((int64_t)(xx - x) * 2 - w) * 1024 / w;
                            int64_t dy = ((int64_t)(yy - y) * 2 - h) * 1024 / h;
                            inside = dx * dx + dy * dy <= 1048576;
                        }
                        assert(pixels[yy * 320 + xx] == (inside ? 0xffff : 0));
                    }
                }
            }
        }
    }
    puts("comic ellipse equivalence: PASS");
    return 0;
}
