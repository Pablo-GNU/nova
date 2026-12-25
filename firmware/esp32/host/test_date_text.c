#include <assert.h>
#include <string.h>
#include <time.h>
#include "ui/date_text.h"

int main(void)
{
    char clock[6];
    char date[64];
    struct tm value = {0};
    value.tm_hour = 9;
    value.tm_min = 7;
    value.tm_wday = 1;
    value.tm_mday = 18;
    value.tm_mon = 2;
    assert(date_text_format(&value, clock, sizeof clock, date, sizeof date));
    assert(strcmp(clock, "09:07") == 0);
    assert(strcmp(date, "Lunes, 18 de marzo") == 0);
    value.tm_wday = 0;
    value.tm_mon = 11;
    assert(date_text_format(&value, clock, sizeof clock, date, sizeof date));
    assert(strcmp(date, "Domingo, 18 de diciembre") == 0);
    value.tm_mon = 12;
    assert(!date_text_format(&value, clock, sizeof clock, date, sizeof date));
    return 0;
}
