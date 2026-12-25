#include "ui/boot_button.h"
#include <assert.h>
#include <stdio.h>

int main(void)
{
    boot_button b = {0};
    assert(boot_button_update(&b, 0, 0) == BOOT_NONE);
    assert(boot_button_update(&b, 1, 10) == BOOT_NONE);
    assert(boot_button_update(&b, 0, 20) == BOOT_NONE);
    assert(boot_button_update(&b, 1, 25) == BOOT_NONE);
    assert(boot_button_update(&b, 1, 55) == BOOT_NONE);
    assert(boot_button_update(&b, 0, 100) == BOOT_NONE);
    assert(boot_button_update(&b, 1, 110) == BOOT_NONE);
    assert(boot_button_update(&b, 0, 115) == BOOT_NONE);
    assert(boot_button_update(&b, 0, 144) == BOOT_NONE);
    assert(boot_button_update(&b, 0, 145) == BOOT_SHORT);
    assert(boot_button_update(&b, 0, 200) == BOOT_NONE);
    assert(boot_button_update(&b, 1, 300) == BOOT_NONE);
    assert(boot_button_update(&b, 1, 330) == BOOT_NONE);
    assert(boot_button_update(&b, 1, 2299) == BOOT_NONE);
    assert(boot_button_update(&b, 1, 2300) == BOOT_HOLD);
    assert(boot_button_update(&b, 1, 2400) == BOOT_NONE);
    assert(boot_button_update(&b, 0, 2500) == BOOT_NONE);
    assert(boot_button_update(&b, 0, 2530) == BOOT_NONE);
    boot_button initial = {0};
    assert(boot_button_update(&initial, 1, 0) == BOOT_NONE);
    assert(boot_button_update(&initial, 1, 30) == BOOT_NONE);
    assert(boot_button_update(&initial, 0, 100) == BOOT_NONE);
    assert(boot_button_update(&initial, 0, 130) == BOOT_SHORT);
    boot_button noise = {0};
    assert(boot_button_update(&noise, 0, 0) == BOOT_NONE);
    assert(boot_button_update(&noise, 1, 10) == BOOT_NONE);
    assert(boot_button_update(&noise, 0, 39) == BOOT_NONE);
    assert(boot_button_update(&noise, 0, 70) == BOOT_NONE);
    boot_button boundary = {0};
    assert(boot_button_update(&boundary, 1, 0) == BOOT_NONE);
    assert(boot_button_update(&boundary, 1, 30) == BOOT_NONE);
    assert(boot_button_update(&boundary, 0, 1999) == BOOT_NONE);
    assert(boot_button_update(&boundary, 0, 2029) == BOOT_SHORT);
    boot_button boot_hold = {0};
    assert(boot_button_update(&boot_hold, 1, 0) == BOOT_NONE);
    assert(boot_button_update(&boot_hold, 1, 2000) == BOOT_HOLD);
    assert(boot_button_update(&boot_hold, 0, 2010) == BOOT_NONE);
    assert(boot_button_update(&boot_hold, 0, 2040) == BOOT_NONE);
    boot_button gap = {0};
    assert(boot_button_update(&gap, 0, 0) == BOOT_NONE);
    assert(boot_button_update(&gap, 1, 10) == BOOT_NONE);
    assert(boot_button_update(&gap, 0, 3000) == BOOT_HOLD);
    assert(boot_button_update(&gap, 0, 3030) == BOOT_NONE);
    puts("boot button: PASS");
    return 0;
}
