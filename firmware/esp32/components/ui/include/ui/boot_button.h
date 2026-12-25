#ifndef UI_BOOT_BUTTON_H
#define UI_BOOT_BUTTON_H
#include <stdint.h>

typedef enum { BOOT_NONE, BOOT_SHORT, BOOT_HOLD } boot_action;
typedef struct {
    uint64_t changed_at;
    uint64_t down_at;
    int initialized;
    int raw_down;
    int stable_down;
    int held;
} boot_button;

boot_action boot_button_update(boot_button *button, int down, uint64_t now);
#endif
