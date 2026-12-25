#ifndef UI_DATE_TEXT_H
#define UI_DATE_TEXT_H

#include <stddef.h>
#include <time.h>

int date_text_format(const struct tm *value, char *clock, size_t clock_size,
                     char *date, size_t date_size);

#endif
