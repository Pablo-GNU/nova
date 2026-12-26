#include "power_board.h"

int main(void)
{
    power_inputs_t inputs = {0};
    power_board_init();
    power_board_raise();
    power_board_ui(true, true);
    power_board_tick(&inputs);
    power_board_tick(0);
    return 0;
}
