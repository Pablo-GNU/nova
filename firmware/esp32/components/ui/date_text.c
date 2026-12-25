#include "ui/date_text.h"
#include <stdio.h>

int date_text_format(const struct tm *value, char *clock, size_t clock_size,
                     char *date, size_t date_size)
{
    static const char *const days[] = {
        "Domingo", "Lunes", "Martes", "Miércoles", "Jueves", "Viernes", "Sábado"
    };
    static const char *const months[] = {
        "enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto",
        "septiembre", "octubre", "noviembre", "diciembre"
    };
    if (!value || !clock || !date || value->tm_wday < 0 || value->tm_wday > 6 ||
        value->tm_mon < 0 || value->tm_mon > 11 || value->tm_hour < 0 ||
        value->tm_hour > 23 || value->tm_min < 0 || value->tm_min > 59 ||
        value->tm_mday < 1 || value->tm_mday > 31) {
        return 0;
    }
    int a = snprintf(clock, clock_size, "%02d:%02d", value->tm_hour, value->tm_min);
    int b = snprintf(date, date_size, "%s, %d de %s", days[value->tm_wday],
                     value->tm_mday, months[value->tm_mon]);
    return a >= 0 && b >= 0 && (size_t)a < clock_size && (size_t)b < date_size;
}
