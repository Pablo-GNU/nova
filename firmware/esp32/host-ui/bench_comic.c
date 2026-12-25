#define _POSIX_C_SOURCE 200809L
#include "ui/comic_view.h"

#include <inttypes.h>
#include <stdio.h>
#include <time.h>

static uint16_t pixels[320 * 480];

static uint64_t now_ns(void)
{
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)now.tv_sec * UINT64_C(1000000000) + (uint64_t)now.tv_nsec;
}

int main(void)
{
    static const char *names[] = {
        "idle", "listening", "thinking", "speaking", "follow-up", "notice", "approval",
        "muted", "offline", "error", "night"
    };
    ui_canvas canvas;
    ui_canvas_init(&canvas, pixels);
    puts("screen          ms/draw (200 draws)");
    for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
        comic_view view = {0};
        view.screen = (comic_screen)screen;
        view.volume = 70;
        view.level = 3;
        uint64_t start = now_ns();
        for (int i = 0; i < 200; i++) {
            comic_view_draw(&canvas, &view, (uint64_t)i * 200);
        }
        uint64_t elapsed = now_ns() - start;
        printf("%-15s %.3f\n", names[screen], (double)elapsed / 200000000.0);
    }
    return 0;
}
