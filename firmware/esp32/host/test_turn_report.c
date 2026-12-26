#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "turn_report.h"

static char line[256];
static unsigned lines;

void turn_report_emit(const char *text)
{
    assert(strlen(text) < sizeof(line));
    strcpy(line, text);
    lines++;
}

int main(void)
{
    int16_t block[320];
    nova_endpoint_stats stats = { .blocks = 100, .loud = 5, .started_ms = 140,
                                  .floor_rms = 10, .peak_rms = 200 };
    turn_report_begin(1, 223, 24000);
    for (unsigned b = 0; b < 75; b++)
    {
        for (unsigned i = 0; i < 320; i++)
        {
            block[i] = b < 60 ? 100 : 200;
        }
        turn_report_preroll(block, 320);
        turn_report_sent(320);
    }
    turn_report_sent(320);
    turn_report_end("heard", &stats);
    assert(lines == 1);
    assert(strcmp(line, "voice: turn wake=1 mean=223 end=heard blocks=100 loud=5 "
                        "started_ms=140 floor_rms=10 peak_rms=200 pre_rms=126 "
                        "pre_tail_rms=200 sent=24320") == 0);
    turn_report_end("heard", &stats);
    assert(lines == 1);
    const char *reasons[] = { "nothing", "core_cancel", "touch", "link_lost", "limit" };
    for (unsigned i = 0; i < sizeof(reasons) / sizeof(reasons[0]); i++)
    {
        turn_report_begin(0, 0, 0);
        turn_report_end(reasons[i], NULL);
        assert(lines == i + 2);
        assert(strstr(line, reasons[i]) != NULL);
        turn_report_end(reasons[i], NULL);
        assert(lines == i + 2);
    }
    turn_report_begin(1, 205, 0);
    turn_report_begin(0, 0, 0);
    assert(lines == 7 && strstr(line, "end=replaced") != NULL);
    turn_report_end("touch", NULL);
    assert(lines == 8);
    turn_report_begin(1, 200, 6400);
    for (unsigned b = 0; b < 20; b++)
    {
        for (unsigned i = 0; i < 320; i++)
        {
            block[i] = b < 5 ? 100 : 200;
        }
        turn_report_preroll(block, 320);
    }
    turn_report_end("limit", NULL);
    assert(lines == 9);
    assert(strstr(line, "pre_rms=180 pre_tail_rms=200 sent=0") != NULL);
    turn_report_begin(1, 200, 1);
    block[0] = -32768;
    turn_report_preroll(block, 1);
    turn_report_end("limit", NULL);
    assert(lines == 10);
    assert(strstr(line, "pre_rms=32768 pre_tail_rms=32768 sent=0") != NULL);
    return 0;
}
