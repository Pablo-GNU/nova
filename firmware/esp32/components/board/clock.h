#ifndef BOARD_CLOCK_H
#define BOARD_CLOCK_H
#include <stddef.h>
void board_clock_start(void);
int board_clock_valid(void);
int board_clock_text(char *clock, size_t clock_size, char *date, size_t date_size);
#endif
