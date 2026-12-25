#ifndef UI_NAME_TEXT_H
#define UI_NAME_TEXT_H
#include <stddef.h>
#include <stdint.h>
/* Input is at most 32 bytes; output has space for 128 bytes and a terminator. */
void ui_name_text(char out[129], const uint8_t *bytes, size_t len);
#endif
