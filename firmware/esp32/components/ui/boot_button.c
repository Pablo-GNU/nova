#include "ui/boot_button.h"

boot_action boot_button_update(boot_button *button, int down, uint64_t now)
{
    down = !!down;
    if (!button->initialized) {
        button->initialized = 1;
        button->raw_down = down;
        button->changed_at = now;
        button->down_at = now;
        return BOOT_NONE;
    }
    if (button->raw_down && !button->stable_down && now - button->changed_at >= 30) {
        button->stable_down = 1;
        button->down_at = button->changed_at;
    }
    if (button->raw_down != down) {
        button->raw_down = down;
        button->changed_at = now;
    }
    if (button->stable_down && !button->held && now - button->down_at >= 2000 &&
        (down || button->changed_at == now)) {
        button->held = 1;
        return BOOT_HOLD;
    }
    if (!down && button->stable_down && now - button->changed_at >= 30) {
        button->stable_down = 0;
        if (button->held) {
            button->held = 0;
            return BOOT_NONE;
        }
        return BOOT_SHORT;
    }
    return BOOT_NONE;
}
